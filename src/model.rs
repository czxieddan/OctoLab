use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Delivery {
    #[serde(flatten)]
    pub summary: DeliverySummary,
    pub url: Option<String>,
    pub request: DeliveryRequest,
    pub response: Option<DeliveryResponse>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeliveryRequest {
    #[serde(default)]
    pub headers: Value,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveryResponse {
    #[serde(default)]
    pub headers: Value,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliverySummary {
    pub id: u64,
    pub guid: String,
    pub delivered_at: String,
    pub event: String,
    pub action: Option<String>,
    #[serde(default)]
    pub redelivery: bool,
    pub duration: Option<f64>,
    pub status: Option<String>,
    pub status_code: Option<u16>,
    pub installation_id: Option<u64>,
    pub repository_id: Option<u64>,
    pub throttled_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
}

impl Delivery {
    pub fn metadata(&self) -> DeliverySummary {
        let field = |pointer| {
            self.request
                .payload
                .pointer(pointer)?
                .as_str()
                .map(str::to_owned)
        };
        DeliverySummary {
            repository: field("/repository/full_name"),
            sender: field("/sender/login"),
            ..self.summary.clone()
        }
    }

    pub fn payload(&self) -> anyhow::Result<&Value> {
        anyhow::ensure!(
            !self.request.payload.is_null(),
            "GitHub did not provide a request payload for delivery {}",
            self.summary.id
        );
        Ok(&self.request.payload)
    }
}

impl DeliverySummary {
    pub fn successful(&self) -> bool {
        self.status_code
            .is_some_and(|code| (200..300).contains(&code))
    }

    pub fn search_text(&self) -> String {
        let outcome = if self.successful() {
            "success"
        } else {
            "failed"
        };
        let kind = if self.redelivery { "redelivery" } else { "" };
        format!(
            "{} {} {} {} {} {} {} {} {} {outcome} {kind}",
            self.id,
            self.guid,
            self.delivered_at,
            self.event,
            self.action.as_deref().unwrap_or_default(),
            self.repository.as_deref().unwrap_or_default(),
            self.sender.as_deref().unwrap_or_default(),
            self.status.as_deref().unwrap_or_default(),
            self.status_code
                .map(|code| code.to_string())
                .unwrap_or_default(),
        )
        .to_lowercase()
    }
}

// Never serialize a transport error string: it can include the URL or a receiver's text.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum ReplayFailure {
    Timeout,
    Connection,
    Response,
    #[serde(other)]
    Request,
}

impl std::fmt::Display for ReplayFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Timeout => "request timed out",
            Self::Connection => "could not connect to receiver",
            Self::Response => "failed to read receiver response",
            Self::Request => "request failed",
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayRecord {
    pub id: u64,
    pub delivery_id: u64,
    #[serde(deserialize_with = "read_target")]
    pub target: String,
    pub created_at: u64,
    pub status_code: Option<u16>,
    pub elapsed_ms: u128,
    pub invalid_signature: bool,
    pub error: Option<ReplayFailure>,
}

impl ReplayRecord {
    pub fn new(
        delivery_id: u64,
        target: &str,
        invalid_signature: bool,
        attempt: &crate::replay::ReplayAttempt,
    ) -> Self {
        Self {
            id: 0,
            delivery_id,
            target: safe_target(target),
            created_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            status_code: attempt.status.map(|status| status.as_u16()),
            elapsed_ms: attempt.elapsed_ms,
            invalid_signature,
            error: attempt.error,
        }
    }

    pub fn diagnostic(&self) -> String {
        let status = self
            .status_code
            .map_or_else(|| "no HTTP response".into(), |code| format!("HTTP {code}"));
        let mut text = format!(
            "Delivery #{} · {status} · {} ms · {}",
            self.delivery_id, self.elapsed_ms, self.target
        );
        if let Some(error) = &self.error {
            text.push_str(&format!(" · {error}"));
        }
        if self.invalid_signature {
            text.push_str(" · invalid-signature");
        }
        text
    }
}

fn read_target<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(safe_target(&String::deserialize(deserializer)?))
}

fn safe_target(target: &str) -> String {
    let Ok(mut url) = url::Url::parse(target) else {
        return "[invalid target]".into();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    url.to_string()
}

pub fn matches_query(text: &str, query: &str) -> bool {
    query.split_whitespace().all(|word| text.contains(word))
}

#[cfg(test)]
pub fn sample(id: u64, payload: Value) -> Delivery {
    serde_json::from_value(serde_json::json!({
        "id": id, "guid": "test-guid", "event": "issues", "action": "opened",
        "delivered_at": "2026-01-01T00:00:00Z", "status_code": 200,
        "request": {"headers": null, "payload": payload},
        "response": {"headers": null, "payload": null}
    }))
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::{ReplayRecord, sample};
    use crate::replay::ReplayAttempt;
    use reqwest::StatusCode;
    use serde_json::{Value, json};

    #[test]
    fn parses_delivery_with_nullable_github_request_and_response_fields() {
        let delivery = sample(42, Value::Null);
        assert_eq!(delivery.summary.id, 42);
        assert!(delivery.payload().is_err());
        assert!(delivery.request.headers.is_null());
        assert!(delivery.response.is_some());
    }

    #[test]
    fn replay_history_redacts_url_userinfo_query_and_fragment() {
        let attempt = ReplayAttempt {
            status: Some(StatusCode::OK),
            response_body: "echoed-private-value".into(),
            elapsed_ms: 12,
            error: None,
        };
        let record = ReplayRecord::new(
            7,
            "http://alice:secret@127.0.0.1:3000/hook?token=private#fragment",
            false,
            &attempt,
        );
        assert_eq!(record.target, "http://127.0.0.1:3000/hook");
        assert!(!record.diagnostic().contains("secret"));
        assert!(!record.diagnostic().contains("private"));
        let saved = serde_json::to_string(&record).unwrap();
        assert!(!saved.contains("private"));
        let mut legacy = json!(record);
        legacy["error"] = json!("network error: private data");
        legacy["target"] = json!("http://localhost/hook?token=private");
        legacy["response_body"] = json!("private echo");
        let loaded: ReplayRecord = serde_json::from_value(legacy).unwrap();
        assert!(!loaded.diagnostic().contains("private"));
    }

    #[test]
    fn payload_metadata_survives_scalar_search() {
        let delivery = sample(
            42,
            json!({"repository": {"full_name": "Org/Repo"}, "sender": {"login": "dev"}}),
        );
        let metadata = delivery.metadata();
        assert_eq!(metadata.repository.as_deref(), Some("Org/Repo"));
        assert_eq!(metadata.sender.as_deref(), Some("dev"));
    }
}
