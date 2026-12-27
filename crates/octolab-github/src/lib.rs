//! Authenticated GitHub REST requests and short-lived GitHub App tokens.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
pub use reqwest::Method as HttpMethod;
use reqwest::{Client, Response, StatusCode, Url, header};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use thiserror::Error;
use url::Host;

#[derive(Debug, Error)]
pub enum GithubError {
    #[error("invalid GitHub API base URL: {0}")]
    InvalidBaseUrl(#[source] url::ParseError),
    #[error("use an HTTPS API root without credentials, query or fragment (HTTP only on loopback)")]
    UnsupportedBaseUrl,
    #[error("API endpoint must be a relative path within the configured API root")]
    InvalidEndpoint,
    #[error("GET and HEAD requests cannot include a JSON body")]
    UnexpectedBody,
    #[error("failed to construct GitHub HTTP client: {0}")]
    Client(#[source] reqwest::Error),
    #[error("GitHub App ID is required")]
    MissingAppId,
    #[error("GitHub App private key must be a valid RSA PEM: {0}")]
    InvalidPrivateKey(#[source] jsonwebtoken::errors::Error),
    #[error("failed to sign GitHub App JWT: {0}")]
    Jwt(#[source] jsonwebtoken::errors::Error),
    #[error("system clock is before the Unix epoch")]
    Clock,
    #[error("GitHub request failed: {0}")]
    Request(#[source] reqwest::Error),
    #[error("GitHub API returned HTTP {status} for {endpoint}")]
    Api {
        endpoint: String,
        status: StatusCode,
        retry_after: Option<String>,
        rate_limit_reset: Option<u64>,
    },
    #[error("GitHub returned invalid JSON: {0}")]
    Decode(#[source] reqwest::Error),
}

/// A reusable authenticated client for GitHub.com and GitHub Enterprise Server.
///
/// ```no_run
/// use octolab_github::{GithubApiClient, HttpMethod};
/// use serde::Deserialize;
///
/// #[derive(Deserialize)]
/// struct Repository { full_name: String }
///
/// # async fn example(token: &str) -> Result<(), Box<dyn std::error::Error>> {
/// let github = GithubApiClient::new("https://api.github.com/", "example-app/1.0")?;
/// let repo: Repository = github
///     .request_json(HttpMethod::GET, token, "repos/octo-org/octo-repo", &[], None)
///     .await?;
/// println!("{}", repo.full_name);
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct GithubApiClient {
    client: Client,
    base_url: Url,
    api_version: String,
    timeout: Duration,
}

impl GithubApiClient {
    /// Creates a client for a GitHub API root, such as `https://host/api/v3/`.
    pub fn new(base_url: &str, user_agent: &str) -> Result<Self, GithubError> {
        let mut base_url = Url::parse(base_url).map_err(GithubError::InvalidBaseUrl)?;
        if !valid_root(&base_url) {
            return Err(GithubError::UnsupportedBaseUrl);
        }
        if !base_url.path().ends_with('/') {
            base_url
                .path_segments_mut()
                .map_err(|_| GithubError::UnsupportedBaseUrl)?
                .push("");
        }
        let mut builder = Client::builder()
            .user_agent(user_agent)
            .redirect(reqwest::redirect::Policy::none());
        if base_url.scheme() == "http" {
            builder = builder.no_proxy();
        }
        Ok(Self {
            client: builder.build().map_err(GithubError::Client)?,
            base_url,
            api_version: "2022-11-28".to_owned(),
            timeout: Duration::from_secs(30),
        })
    }

    pub fn with_api_version(mut self, api_version: impl Into<String>) -> Self {
        self.api_version = api_version.into();
        self
    }

    /// Sets the total time budget per request, including reading the body.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Return a successful response, including its headers and status. Use this
    /// for pagination, non-JSON bodies and 204 responses. Redirects are errors.
    /// Pass a relative path with any reserved characters in path components
    /// percent-encoded. Query values are encoded by the client.
    pub async fn request(
        &self,
        method: HttpMethod,
        token: &str,
        endpoint: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Response, GithubError> {
        if body.is_some() && matches!(method, HttpMethod::GET | HttpMethod::HEAD) {
            return Err(GithubError::UnexpectedBody);
        }
        let url = self.endpoint_url(endpoint)?;
        let mut request = self
            .client
            .request(method, url)
            .timeout(self.timeout)
            .header(header::ACCEPT, "application/vnd.github+json")
            .bearer_auth(token)
            .header("X-GitHub-Api-Version", &self.api_version);
        if !query.is_empty() {
            request = request.query(query);
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .await
            .map_err(|e| GithubError::Request(e.without_url()))?;
        if !response.status().is_success() {
            return Err(api_error(endpoint, &response));
        }
        Ok(response)
    }

    /// Decode the body using the caller's own response type.
    pub async fn request_json<T: DeserializeOwned>(
        &self,
        method: HttpMethod,
        token: &str,
        endpoint: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<T, GithubError> {
        self.request(method, token, endpoint, query, body)
            .await?
            .json()
            .await
            .map_err(|e| GithubError::Decode(e.without_url()))
    }

    fn endpoint_url(&self, endpoint: &str) -> Result<Url, GithubError> {
        if !valid_endpoint(endpoint) {
            return Err(GithubError::InvalidEndpoint);
        }
        let url = self
            .base_url
            .join(endpoint)
            .map_err(|_| GithubError::InvalidEndpoint)?;
        if !url.as_str().starts_with(self.base_url.as_str()) {
            return Err(GithubError::InvalidEndpoint);
        }
        Ok(url)
    }
}

fn valid_endpoint(endpoint: &str) -> bool {
    !endpoint.starts_with('/')
        && endpoint.trim() == endpoint
        && !endpoint.contains(['?', '#', '\\'])
        && !endpoint.chars().any(|c| c.is_ascii_control())
        && !endpoint.split('/').next().unwrap_or_default().contains(':')
        && !unsafe_path(endpoint)
}

fn unsafe_path(path: &str) -> bool {
    let decoded = percent_encoding::percent_decode_str(path).decode_utf8_lossy();
    decoded.contains('\\') || decoded.split('/').any(|part| matches!(part, "." | ".."))
}

fn valid_root(url: &Url) -> bool {
    let trusted_scheme = match (url.scheme(), url.host()) {
        ("https", Some(_)) => true,
        ("http", Some(Host::Ipv4(ip))) => ip.is_loopback(),
        ("http", Some(Host::Ipv6(ip))) => ip.is_loopback(),
        _ => false,
    };
    trusted_scheme && clean_root(url)
}

fn clean_root(url: &Url) -> bool {
    url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

fn api_error(endpoint: &str, response: &Response) -> GithubError {
    let headers = response.headers();
    let text = |key: &str| headers.get(key).and_then(|h| h.to_str().ok());
    let rate_limit_reset = if text("x-ratelimit-remaining") == Some("0") {
        text("x-ratelimit-reset").and_then(|s| s.parse().ok())
    } else {
        None
    };
    GithubError::Api {
        endpoint: endpoint.to_owned(),
        status: response.status(),
        retry_after: text("retry-after").map(str::to_owned),
        rate_limit_reset,
    }
}

/// Sign a short-lived RS256 JWT for GitHub App authentication. The issuer
/// can be an app ID or client ID. The token is backdated for clock skew.
pub fn sign_app_jwt(app_id: &str, private_key_pem: &[u8]) -> Result<String, GithubError> {
    if app_id.trim().is_empty() {
        return Err(GithubError::MissingAppId);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| GithubError::Clock)?
        .as_secs();
    let key = EncodingKey::from_rsa_pem(private_key_pem).map_err(GithubError::InvalidPrivateKey)?;
    let claims = AppClaims {
        iat: now.saturating_sub(60),
        exp: now + 540,
        iss: app_id,
    };
    encode(&Header::new(Algorithm::RS256), &claims, &key).map_err(GithubError::Jwt)
}

#[derive(Serialize)]
struct AppClaims<'a> {
    iat: u64,
    exp: u64,
    iss: &'a str,
}

#[cfg(test)]
mod tests;
