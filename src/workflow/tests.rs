use std::time::Duration;

use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

use super::{GithubClient, Store, sync_pages};
use crate::model::sample;

const PAGE: &str = "?per_page=100";
const NEXT: &str = "?per_page=100&cursor=a%2Fb";
const LINK: &str = "Link: <https://example.invalid/?cursor=a%2Fb>; rel=\"next\"\r\n";

type Reply = (&'static str, u16, &'static str, Value);

async fn server(replies: Vec<Reply>) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v3", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        for (path, status, extra, body) in replies {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut headers = Vec::new();
            while !headers.ends_with(b"\r\n\r\n") {
                headers.push(stream.read_u8().await.unwrap());
            }
            let request = String::from_utf8(headers).unwrap();
            assert!(
                request.starts_with(&format!("GET /api/v3/app/hook/deliveries{path} HTTP/1.1")),
                "{request}"
            );
            assert!(request.contains("authorization: Bearer local-test"));
            let body = body.to_string();
            let reply = format!(
                "HTTP/1.1 {status} Test\r\nConnection: close\r\n{extra}Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    (base, task)
}

#[tokio::test]
async fn resumes_after_a_limit_and_failed_download_without_refetching_saved_ids() {
    timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("archive.redb")).unwrap();
        let newer = sample(9, json!({"action": "opened"}));
        let older = sample(8, json!({"action": "closed"}));
        let first = || (PAGE, 200, LINK, json!([newer.summary, newer.summary]));
        let second = || (NEXT, 200, "", json!([newer.summary, older.summary]));
        let busy = || ("/8", 503, "Retry-After: 0\r\n", Value::Null);
        let (base, task) = server(vec![
            first(),
            ("/9", 200, "", json!(newer)),
            first(),
            second(),
            busy(),
            busy(),
            busy(),
            first(),
            second(),
            ("/8", 200, "", json!(older)),
            first(),
            second(),
        ])
        .await;
        let mut client = GithubClient::new(&base, || Ok("local-test".into())).unwrap();
        assert_eq!(
            sync_pages(&mut client, &store, 1, "1", &base)
                .await
                .unwrap(),
            1
        );
        assert!(
            sync_pages(&mut client, &store, 5, "1", &base)
                .await
                .is_err()
        );
        assert!(store.contains(9).unwrap());
        assert_eq!(
            sync_pages(&mut client, &store, 5, "1", &base)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            sync_pages(&mut client, &store, 5, "1", &base)
                .await
                .unwrap(),
            0
        );
        task.await.unwrap();
        assert_eq!(
            store.require(8).unwrap().request.payload["action"],
            "closed"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn rejects_mismatched_details_and_repeated_cursors() {
    timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("archive.redb")).unwrap();
        let (base, task) = server(vec![
            (PAGE, 200, "", json!([sample(4, Value::Null).summary])),
            ("/4", 200, "", json!(sample(5, Value::Null))),
            (PAGE, 200, LINK, json!([])),
            (NEXT, 200, LINK, json!([])),
        ])
        .await;
        let mut client = GithubClient::new(&base, || Ok("local-test".into())).unwrap();
        for expected in ["different delivery", "repeated delivery cursor"] {
            let error = sync_pages(&mut client, &store, 10, "1", &base)
                .await
                .unwrap_err();
            assert!(error.to_string().contains(expected));
        }
        task.await.unwrap();
        assert!(store.list_summaries().unwrap().is_empty());
    })
    .await
    .unwrap();
}
