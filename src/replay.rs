use std::time::Instant;

use anyhow::{Context, Result, ensure};
use hmac::{Hmac, KeyInit, Mac};
use reqwest::{Client, StatusCode, Url};
use sha2::Sha256;
use url::Host;

use crate::model::{Delivery, ReplayFailure};

type WebhookMac = Hmac<Sha256>;
const RESPONSE_LIMIT: usize = 16 * 1024;
const REQUEST_LIMIT: usize = 25 * 1024 * 1024;

#[derive(Debug)]
pub struct ReplayAttempt {
    pub status: Option<StatusCode>,
    pub response_body: String,
    pub elapsed_ms: u128,
    pub error: Option<ReplayFailure>,
}

pub async fn replay(
    delivery: &Delivery,
    target: &str,
    secret: &str,
    invalid_signature: bool,
    repeat: u8,
    allow_remote: bool,
) -> Result<Vec<ReplayAttempt>> {
    ensure!(
        (1..=20).contains(&repeat),
        "repeat count must be between 1 and 20"
    );
    let target = validate_target(target, allow_remote)?;
    let body = serde_json::to_vec(delivery.payload()?).context("failed to encode payload")?;
    ensure!(
        body.len() <= REQUEST_LIMIT,
        "payload exceeds the 25 MiB replay limit"
    );
    let signature = sign_payload(secret, &body, invalid_signature)?;
    let client = Client::builder()
        .no_proxy()
        .resolve("localhost", ([127, 0, 0, 1], 0).into())
        .resolve("localhost.", ([127, 0, 0, 1], 0).into())
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .context("failed to build replay client")?;
    let mut attempts = Vec::with_capacity(usize::from(repeat));
    for _ in 0..repeat {
        attempts.push(send_once(&client, delivery, &target, &body, &signature).await);
    }
    Ok(attempts)
}

fn validate_target(target: &str, allow_remote: bool) -> Result<Url> {
    let url = Url::parse(target).context("invalid replay target URL")?;
    ensure!(
        matches!(url.scheme(), "http" | "https") && url.host().is_some(),
        "replay target must be an HTTP or HTTPS URL"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "replay target URL must not contain credentials"
    );
    ensure!(
        allow_remote || is_loopback(&url),
        "replay is restricted to loopback addresses; pass --allow-remote to override"
    );
    Ok(url)
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        Some(Host::Domain("localhost" | "localhost.")) => true,
        _ => false,
    }
}

fn sign_payload(secret: &str, body: &[u8], invalid: bool) -> Result<String> {
    let mut mac =
        WebhookMac::new_from_slice(secret.as_bytes()).context("invalid webhook secret")?;
    mac.update(body);
    let mut signature = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));
    if invalid {
        let replacement = if signature.as_bytes()[7] == b'0' {
            '1'
        } else {
            '0'
        };
        signature.replace_range(7..8, &replacement.to_string());
    }
    Ok(signature)
}

async fn send_once(
    client: &Client,
    delivery: &Delivery,
    target: &Url,
    body: &[u8],
    signature: &str,
) -> ReplayAttempt {
    let started = Instant::now();
    let mut request = client
        .post(target.clone())
        .header("content-type", "application/json");
    for (name, value) in delivery.request.headers.as_object().into_iter().flatten() {
        if safe_header(name)
            && let Some(value) = value.as_str()
        {
            request = request.header(name, value);
        }
    }
    match request
        .header("x-github-delivery", &delivery.summary.guid)
        .header("x-github-event", &delivery.summary.event)
        .header("x-hub-signature-256", signature)
        .body(body.to_vec())
        .send()
        .await
    {
        Err(error) => attempt(None, String::new(), started, Some(classify(&error))),
        Ok(response) => read_response(response, started).await,
    }
}

fn classify(error: &reqwest::Error) -> ReplayFailure {
    if error.is_timeout() {
        ReplayFailure::Timeout
    } else if error.is_connect() {
        ReplayFailure::Connection
    } else if error.is_body() || error.is_decode() {
        ReplayFailure::Response
    } else {
        ReplayFailure::Request
    }
}

async fn read_response(mut response: reqwest::Response, started: Instant) -> ReplayAttempt {
    let mut captured = Vec::with_capacity(1024);
    let mut failure = None;
    while captured.len() < RESPONSE_LIMIT {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let remaining = RESPONSE_LIMIT - captured.len();
                captured.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
            }
            Ok(None) => break,
            Err(error) => {
                failure = Some(classify(&error));
                break;
            }
        }
    }
    attempt(
        Some(response.status()),
        String::from_utf8_lossy(&captured).into_owned(),
        started,
        failure,
    )
}

fn safe_header(name: &str) -> bool {
    [
        "x-github-hook-id",
        "x-github-hook-installation-target-id",
        "x-github-hook-installation-target-type",
    ]
    .iter()
    .any(|allowed| name.eq_ignore_ascii_case(allowed))
}

fn attempt(
    status: Option<StatusCode>,
    response_body: String,
    started: Instant,
    error: Option<ReplayFailure>,
) -> ReplayAttempt {
    ReplayAttempt {
        status,
        response_body,
        elapsed_ms: started.elapsed().as_millis(),
        error,
    }
}

#[cfg(test)]
mod tests {
    use super::{WebhookMac, replay, sign_payload, validate_target};
    use crate::model::sample;
    use hmac::{KeyInit, Mac};
    use serde_json::json;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        time::{Duration, timeout},
    };

    #[test]
    fn replay_restricts_remote_hosts_by_default() {
        assert!(validate_target("http://localhost:8080/webhook", false).is_ok());
        assert!(validate_target("http://localhost./webhook", false).is_ok());
        assert!(validate_target("http://[::1]:8080/webhook", false).is_ok());
        assert!(validate_target("https://127.0.0.1/webhook", false).is_ok());
        assert!(validate_target("http://evil.localhost/webhook", false).is_err());
        assert!(validate_target("https://example.com/webhook", false).is_err());
        assert!(validate_target("https://example.com/webhook", true).is_ok());
        assert!(validate_target("http://user@localhost/webhook", false).is_err());
    }

    #[test]
    fn hmac_matches_the_rfc_4231_known_answer() {
        assert_eq!(
            sign_payload("Jefe", b"what do ya want for nothing?", false).unwrap(),
            "sha256=5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[tokio::test]
    async fn loopback_receiver_verifies_duplicates_and_bad_signatures() {
        timeout(Duration::from_secs(8), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let target = format!("http://{}/webhooks/github", listener.local_addr().unwrap());
            let receiver = tokio::spawn(async move {
                let mut signatures = Vec::new();
                for index in 0..3 {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let (headers, body) = read_request(&mut stream).await;
                    assert!(headers.contains("x-github-delivery: test-guid"));
                    assert!(headers.contains("x-github-event: issues"));
                    assert_eq!(body, br#"{"ok":true}"#);
                    let signature = header(&headers, "x-hub-signature-256");
                    let mut mac = WebhookMac::new_from_slice(b"test-secret").unwrap();
                    mac.update(&body);
                    let bytes = hex::decode(signature.trim_start_matches("sha256=")).unwrap();
                    assert_eq!(mac.verify_slice(&bytes).is_ok(), index < 2);
                    signatures.push(signature.to_owned());
                    stream.write_all(b"HTTP/1.1 422 Unprocessable Entity\r\nContent-Length: 17\r\nConnection: close\r\n\r\ninvalid signature").await.unwrap();
                }
                signatures
            });
            let delivery = sample(12, json!({"ok": true}));
            let repeated = replay(&delivery, &target, "test-secret", false, 2, false).await.unwrap();
            let invalid = replay(&delivery, &target, "test-secret", true, 1, false).await.unwrap();
            let signatures = receiver.await.unwrap();
            assert_eq!(signatures[0], signatures[1]);
            assert_ne!(signatures[0], signatures[2]);
            assert_eq!(repeated.len(), 2);
            assert!(repeated.iter().all(|result| result.status.is_some_and(|status| status.as_u16() == 422) && result.response_body == "invalid signature"));
            assert_eq!(invalid[0].status.unwrap().as_u16(), 422);
            assert_eq!(invalid[0].response_body, "invalid signature");
        }).await.unwrap();
    }

    async fn read_request(stream: &mut tokio::net::TcpStream) -> (String, Vec<u8>) {
        let mut bytes = Vec::new();
        while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
            bytes.push(stream.read_u8().await.unwrap());
        }
        let boundary = bytes
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap();
        let headers = String::from_utf8_lossy(&bytes[..boundary]).to_ascii_lowercase();
        let body_start = boundary + 4;
        let length = header(&headers, "content-length").parse::<usize>().unwrap();
        while bytes.len() - body_start < length {
            bytes.push(stream.read_u8().await.unwrap());
        }
        (headers, bytes[body_start..body_start + length].to_vec())
    }

    fn header<'a>(headers: &'a str, name: &str) -> &'a str {
        headers
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then_some(value.trim())
            })
            .unwrap()
    }
}
