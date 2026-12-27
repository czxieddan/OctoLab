use jsonwebtoken::{DecodingKey, Validation, decode};
use rsa::{
    RsaPrivateKey,
    pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

use super::*;

#[test]
fn preserves_enterprise_roots_and_rejects_unrelated_urls() {
    let client =
        GithubApiClient::new("https://github.example.com/api/v3", "consumer-test").unwrap();
    assert_eq!(
        client.endpoint_url("repos/a/b").unwrap().as_str(),
        "https://github.example.com/api/v3/repos/a/b"
    );
    assert_eq!(
        client
            .endpoint_url("repos/a/b/branches/topic%2Fv1%2E0")
            .unwrap()
            .path(),
        "/api/v3/repos/a/b/branches/topic%2Fv1%2E0"
    );
    for path in [
        "/absolute",
        " //other.org",
        "../settings",
        "%2e./user",
        "repos?token=x",
        "https://other.org",
    ] {
        assert!(client.endpoint_url(path).is_err(), "{path}");
    }
    for base in [
        "file:///github",
        "http://example.com",
        "https://user@host",
        "https://host/?q=a",
    ] {
        assert!(GithubApiClient::new(base, "test").is_err());
    }
}

#[test]
fn verifies_signed_app_claims_with_an_ephemeral_key() {
    assert!(matches!(
        sign_app_jwt("123", b"invalid"),
        Err(GithubError::InvalidPrivateKey(_))
    ));
    let key = RsaPrivateKey::new(&mut rand_core::OsRng, 2048).unwrap();
    let private = key.to_pkcs8_pem(LineEnding::LF).unwrap();
    let public = key
        .to_public_key()
        .to_public_key_pem(LineEnding::LF)
        .unwrap();
    let token = sign_app_jwt("123", private.as_bytes()).unwrap();
    let public = DecodingKey::from_rsa_pem(public.as_bytes()).unwrap();
    let claims = decode::<Value>(&token, &public, &Validation::new(Algorithm::RS256))
        .unwrap()
        .claims;
    assert_eq!(claims["iss"], "123");
    assert_eq!(
        claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap(),
        600
    );
}

#[tokio::test]
async fn sends_a_bodyless_get_and_exposes_response_headers_on_no_content() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v3", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(stream.read_u8().await.unwrap());
        }
        let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
        assert!(request.starts_with("get /api/v3/user?name=a+b http/1.1"));
        assert!(request.contains("authorization: bearer example"));
        assert!(request.contains("x-github-api-version: test-version"));
        assert!(!request.contains("content-type:"));
        stream
            .write_all(b"HTTP/1.1 204 No Content\r\nETag: test\r\n\r\n")
            .await
            .unwrap();
    });
    let client = GithubApiClient::new(&base, "test")
        .unwrap()
        .with_api_version("test-version")
        .with_timeout(Duration::from_secs(3));
    let response = client
        .request(HttpMethod::GET, "example", "user", &[("name", "a b")], None)
        .await
        .unwrap();
    server.await.unwrap();
    assert!(client.endpoint_url("repos/%2e%2e%2fuser").is_err());
    assert_eq!(response.status(), 204);
    assert_eq!(response.headers()["etag"], "test");
    assert!(matches!(
        client
            .request(HttpMethod::GET, "example", "user", &[], Some(&Value::Null))
            .await,
        Err(GithubError::UnexpectedBody)
    ));
}
