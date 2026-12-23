//! The shared HTTP client and response helpers.

use std::time::Duration;

use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::{Client, RequestBuilder, Response, StatusCode};

use crate::core::config::Config;
use crate::core::error::{Error, Result};
use crate::core::models::Site;
use crate::core::ratelimit::{RetryPolicy, TokenBucket};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Longest wait for the next bytes of a response; downloads may take longer in total.
const READ_TIMEOUT: Duration = Duration::from_secs(60);
/// Longest error message kept from a response body.
const MAX_MESSAGE_CHARS: usize = 300;

/// Builds the one client the app shares: rustls TLS, the configured
/// User-Agent and optional HTTP or SOCKS5 proxy.
pub fn build_client(config: &Config) -> Result<Client> {
    let mut builder = Client::builder()
        .user_agent(config.user_agent.trim())
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .gzip(true);
    if let Some(proxy) = &config.proxy {
        builder = builder.proxy(reqwest::Proxy::all(proxy)?);
    }
    Ok(builder.build()?)
}

/// Statuses worth retrying after a pause: rate limited or temporarily down.
pub(crate) fn is_transient(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::TOO_MANY_REQUESTS
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    )
}

/// `Retry-After` in seconds. The HTTP-date form is ignored.
pub(crate) fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?;
    value.trim().parse::<u64>().ok().map(Duration::from_secs)
}

/// Sends `request`, waiting for `limiter` before every try and retrying
/// transient statuses and connection failures with `policy`'s backoff.
/// The last response is returned whatever its status.
pub(crate) async fn send_with_retry(
    limiter: Option<&TokenBucket>,
    policy: &RetryPolicy,
    request: RequestBuilder,
) -> Result<Response> {
    let mut retry = 0;
    loop {
        if let Some(limiter) = limiter {
            limiter.acquire().await;
        }
        let attempt = request
            .try_clone()
            .ok_or_else(|| Error::Download("request cannot be retried".into()))?;
        let result = attempt.send().await;
        let wait = match &result {
            Ok(response) if is_transient(response.status()) => {
                Some(retry_after(response.headers()))
            }
            Ok(_) => None,
            Err(e) if e.is_connect() || e.is_timeout() => Some(None),
            Err(_) => None,
        };
        match wait {
            Some(after) if retry + 1 < policy.max_attempts => {
                tokio::time::sleep(policy.delay(retry, after)).await;
                retry += 1;
            }
            _ => return Ok(result?),
        }
    }
}

/// Sends `request` (rate limited and retried, see [`send_with_retry`]) and
/// returns the body as text.
///
/// A non-2xx status becomes [`Error::Api`], with the API's own message
/// when the body has one.
pub(crate) async fn send_for_text(
    site: Site,
    limiter: Option<&TokenBucket>,
    policy: &RetryPolicy,
    request: RequestBuilder,
) -> Result<String> {
    let response = send_with_retry(limiter, policy, request).await?;
    let status = response.status();
    let body = response.text().await?;
    if !status.is_success() {
        return Err(Error::Api {
            site,
            status: status.as_u16(),
            message: api_message(&body),
        });
    }
    Ok(body)
}

/// A short, readable message from an error body.
pub(crate) fn api_message(body: &str) -> String {
    match serde_json::from_str(body) {
        Ok(serde_json::Value::Object(map)) => {
            for key in ["message", "reason", "error"] {
                if let Some(serde_json::Value::String(text)) = map.get(key) {
                    return shorten(text);
                }
            }
        }
        // Rule34.xxx sends errors as a bare JSON string.
        Ok(serde_json::Value::String(text)) => return shorten(&text),
        _ => {}
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        "(empty response)".to_owned()
    } else {
        shorten(trimmed)
    }
}

fn shorten(text: &str) -> String {
    let mut out: String = text.chars().take(MAX_MESSAGE_CHARS).collect();
    if text.chars().count() > MAX_MESSAGE_CHARS {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_message_prefers_json_fields() {
        assert_eq!(
            api_message(r#"{"success":false,"message":"too many tags"}"#),
            "too many tags"
        );
        assert_eq!(api_message(r#"{"reason":"bad key"}"#), "bad key");
        assert_eq!(
            api_message(r#""Missing authentication""#),
            "Missing authentication"
        );
        assert_eq!(api_message("  plain text \n"), "plain text");
        assert_eq!(api_message(""), "(empty response)");
        let long = "x".repeat(1000);
        assert_eq!(api_message(&long).chars().count(), MAX_MESSAGE_CHARS + 1);
    }

    #[tokio::test]
    async fn transient_statuses_are_retried_then_returned() {
        use wiremock::matchers::path;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(path("/x"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
            .up_to_n_times(2)
            .mount(&server)
            .await;
        Mock::given(path("/x"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;
        let policy = RetryPolicy {
            max_attempts: 3,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(5),
        };
        let client = Client::new();
        let limiter = TokenBucket::new(1000.0, 10);
        let body = send_for_text(
            Site::Danbooru,
            Some(&limiter),
            &policy,
            client.get(format!("{}/x", server.uri())),
        )
        .await
        .unwrap();
        assert_eq!(body, "ok");

        // Out of attempts: the last 503 comes back as an API error.
        Mock::given(path("/down"))
            .respond_with(ResponseTemplate::new(503))
            .expect(3)
            .mount(&server)
            .await;
        let err = send_for_text(
            Site::Danbooru,
            None,
            &policy,
            client.get(format!("{}/down", server.uri())),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Api { status: 503, .. }), "{err:?}");
    }

    #[test]
    fn client_builds_with_and_without_proxy() {
        let mut config = Config::default();
        build_client(&config).unwrap();
        config.proxy = Some("socks5h://127.0.0.1:9050".into());
        build_client(&config).unwrap();
    }
}
