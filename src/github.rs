use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use octolab_github::{GithubApiClient, GithubError, HttpMethod};
use reqwest::StatusCode;
use serde::de::DeserializeOwned;
use zeroize::Zeroizing;

use crate::model::{Delivery, DeliverySummary};

const REFRESH_AFTER: Duration = Duration::from_secs(7 * 60);
const DELIVERIES: &str = "app/hook/deliveries";

pub struct GithubClient {
    api: GithubApiClient,
    sign: Box<dyn Fn() -> Result<String, GithubError> + Send + Sync>,
    token: Zeroizing<String>,
    issued: Instant,
}

impl GithubClient {
    pub fn new(
        base_url: &str,
        sign: impl Fn() -> Result<String, GithubError> + Send + Sync + 'static,
    ) -> Result<Self, GithubError> {
        let user_agent = concat!("OctoLab/", env!("CARGO_PKG_VERSION"));
        Ok(Self {
            api: GithubApiClient::new(base_url, user_agent)?,
            token: Zeroizing::new(sign()?),
            sign: Box::new(sign),
            issued: Instant::now(),
        })
    }

    pub async fn list_deliveries(
        &mut self,
        cursor: Option<&str>,
    ) -> Result<(Vec<DeliverySummary>, Option<String>), GithubError> {
        let mut query = vec![("per_page", "100")];
        if let Some(cursor) = cursor {
            query.push(("cursor", cursor));
        }
        self.get(DELIVERIES, &query).await
    }

    pub async fn fetch_delivery(&mut self, id: u64) -> Result<Delivery, GithubError> {
        let (delivery, _) = self.get(&format!("{DELIVERIES}/{id}"), &[]).await?;
        Ok(delivery)
    }

    async fn get<T: DeserializeOwned>(
        &mut self,
        endpoint: &str,
        query: &[(&str, &str)],
    ) -> Result<(T, Option<String>), GithubError> {
        let mut attempt = 0;
        loop {
            if self.issued.elapsed() >= REFRESH_AFTER {
                self.token = Zeroizing::new((self.sign)()?);
                self.issued = Instant::now();
            }
            let error = match self.request(endpoint, query).await {
                Ok(data) => return Ok(data),
                Err(error) => error,
            };
            let Some(delay) = retry_delay(&error, attempt) else {
                return Err(error);
            };
            attempt += 1;
            tokio::time::sleep(delay).await;
        }
    }

    async fn request<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        query: &[(&str, &str)],
    ) -> Result<(T, Option<String>), GithubError> {
        let response = self
            .api
            .request(HttpMethod::GET, &self.token, endpoint, query, None)
            .await?;
        let next = response
            .headers()
            .get_all("link")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find_map(next_cursor);
        let data = response
            .json()
            .await
            .map_err(|error| GithubError::Decode(error.without_url()))?;
        Ok((data, next))
    }
}

fn next_cursor(link: &str) -> Option<String> {
    link.split(',').find_map(|value| {
        let (url, params) = value.split_once(';')?;
        let next = params
            .split(';')
            .any(|part| matches!(part.trim(), "rel=\"next\"" | "rel=next"));
        if !next {
            return None;
        }
        // Only copy the cursor. Never forward a token to the host from Link.
        let url = url.trim().strip_prefix('<')?.strip_suffix('>')?;
        url::Url::parse(url)
            .ok()?
            .query_pairs()
            .find_map(|(key, value)| (key == "cursor").then(|| value.into_owned()))
    })
}

fn retry_delay(error: &GithubError, attempt: u8) -> Option<Duration> {
    if attempt >= 2 {
        return None;
    }
    let backoff = 1 << attempt;
    let seconds = match error {
        GithubError::Api {
            status,
            retry_after,
            rate_limit_reset,
            ..
        } => api_delay(*status, retry_after.as_deref(), *rate_limit_reset, backoff)?,
        GithubError::Request(source) | GithubError::Decode(source)
            if source.is_timeout() || source.is_connect() =>
        {
            backoff
        }
        _ => return None,
    };
    (seconds <= 30).then(|| Duration::from_secs(seconds))
}

fn api_delay(
    status: StatusCode,
    retry: Option<&str>,
    reset: Option<u64>,
    backoff: u64,
) -> Option<u64> {
    let limited = matches!(
        status,
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
    );
    if !limited && !status.is_server_error() {
        return None;
    }
    if let Some(delay) = retry {
        return delay.parse().ok();
    }
    if let Some(reset) = reset {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
        return Some(reset.saturating_sub(now));
    }
    status.is_server_error().then_some(backoff)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_local_enterprise_api_and_rejects_invalid_schemes() {
        let client = |root| GithubClient::new(root, || Ok("test".into()));
        assert!(client("http://127.0.0.1:8080/").is_ok());
        assert!(client("http://[::1]:8080/api/v3").is_ok());
        assert!(client("file:///tmp/github").is_err());
        assert!(client("http://example.com/").is_err());
    }

    #[test]
    fn follows_only_the_next_cursor_link() {
        let header = "<https://api.github.com/app/hook/deliveries?cursor=prev>; rel=\"prev\", <https://api.github.com/app/hook/deliveries?cursor=a%2Fb&per_page=100>; rel=\"next\"";
        assert_eq!(next_cursor(header).as_deref(), Some("a/b"));
        assert_eq!(
            next_cursor("<https://api.github.com/?cursor=x>; rel=\"last\""),
            None
        );
    }

    #[test]
    fn retries_only_bounded_transient_api_failures() {
        let error = |status, delay: &str| GithubError::Api {
            endpoint: "user".into(),
            status,
            retry_after: Some(delay.into()),
            rate_limit_reset: None,
        };
        let limited = error(StatusCode::TOO_MANY_REQUESTS, "3");
        assert_eq!(retry_delay(&limited, 0).unwrap().as_secs(), 3);
        assert!(retry_delay(&limited, 2).is_none());
        assert!(retry_delay(&error(StatusCode::TOO_MANY_REQUESTS, "120"), 0).is_none());
        assert!(retry_delay(&error(StatusCode::BAD_REQUEST, "0"), 0).is_none());
    }
}
