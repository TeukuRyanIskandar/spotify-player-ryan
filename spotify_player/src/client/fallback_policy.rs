//! FORK-owned: when a request made with the user's own client ID fails, decide whether to
//! retry it once with the ncspot client ID. `WebApiClient` in `spotify.rs` calls [`route`]
//! from each `api_*` method. The policy rules are documented on [`decide`].

use std::future::Future;

use reqwest::{Method, StatusCode};
use rspotify::{http::HttpError, ClientError, ClientResult};
use serde::Deserialize;

use crate::client::middleware::rebuild_response;

/// Runs `call` with `app_client`; if it fails and [`decide`] allows it, runs `call` once more
/// with `ncspot` and returns that result. Without `ncspot` the app client error is returned.
///
/// `url` is relative to the API base (e.g. `me/player/play`).
pub(super) async fn route<'a, C, F, Fut>(
    app_client: &'a C,
    ncspot: Option<&'a C>,
    method: Method,
    url: &str,
    call: F,
) -> ClientResult<String>
where
    F: Fn(&'a C) -> Fut,
    Fut: Future<Output = ClientResult<String>>,
{
    match call(app_client).await {
        Err(error) => match ncspot {
            Some(ncspot) => match evaluate(&method, url, error).await {
                Outcome::RetryWithNcspot => call(ncspot).await,
                Outcome::Return(error) => Err(error),
            },
            None => Err(error),
        },
        ok => ok,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum FallbackDecision {
    Fallback,
    Return(Reason),
}

/// Why the app client error is returned instead of retrying with ncspot.
#[derive(Debug, PartialEq, Eq)]
enum Reason {
    /// 502/503/504 on a non-GET request.
    ServerErrorOnMutation,
    /// Neither a gateway error nor a 4xx (e.g. 500).
    NotRetryable,
    /// A player error reason or "Player command failed" on a `me/player` url.
    PlayerError,
    /// Any other 4xx on a non-GET `me/player` url.
    PlayerCommand,
}

/// Decides whether a failed app client request may be retried with ncspot. This is the one
/// place the policy is described:
///
/// - Transport and other non-status errors: return them ([`evaluate`] handles these).
/// - 502/503/504: fall back for GETs only (mutations are not idempotent).
/// - Other non-4xx statuses (e.g. 500): return.
/// - 4xx, in order:
///   1. 401/429 fall back.
///   2. Scope or dev-mode registration errors fall back, even with a player reason.
///   3. `me/player` urls with a player reason or a "Player command failed" message return:
///      the error concerns the user's account or device, so another client ID cannot
///      succeed.
///   4. Non-GET `me/player` urls return.
///   5. Anything else falls back.
///
/// `body` is the parsed error body; [`evaluate`] reads it for 4xx responses only.
fn decide(
    method: &Method,
    url: &str,
    status: StatusCode,
    body: Option<&ErrorBody>,
) -> FallbackDecision {
    if is_gateway_error(status) {
        return if *method == Method::GET {
            FallbackDecision::Fallback
        } else {
            FallbackDecision::Return(Reason::ServerErrorOnMutation)
        };
    }
    if !status.is_client_error() {
        return FallbackDecision::Return(Reason::NotRetryable);
    }
    match client_error_skips_fallback(method, url, status, body) {
        Some(reason) => FallbackDecision::Return(reason),
        None => FallbackDecision::Fallback,
    }
}

fn is_gateway_error(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT
    )
}

/// Rules 1-5 of [`decide`] for a 4xx `status`.
fn client_error_skips_fallback(
    method: &Method,
    url: &str,
    status: StatusCode,
    body: Option<&ErrorBody>,
) -> Option<Reason> {
    if matches!(
        status,
        StatusCode::UNAUTHORIZED | StatusCode::TOO_MANY_REQUESTS
    ) {
        return None;
    }

    let message = body_message(body).unwrap_or_default();
    let reason = body_reason(body);

    // Errors tied to the custom client ID's own scopes or dev-mode user allowlist
    // (Spotify says "the user may not be registered").
    if [
        "Insufficient client scope",
        "not registered",
        "not be registered",
    ]
    .iter()
    .any(|pattern| message.contains(pattern))
    {
        return None;
    }

    // Player reasons such as `UNKNOWN` are generic, so they only count on player endpoints.
    let is_player_url = url.starts_with("me/player");
    if is_player_url
        && (reason.is_some_and(|reason| PLAYER_ERROR_REASONS.contains(&reason))
            || message.starts_with("Player command failed"))
    {
        return Some(Reason::PlayerError);
    }

    // `GET me/player/...` includes library reads such as recently-played, which ncspot can serve.
    if *method != Method::GET && is_player_url {
        return Some(Reason::PlayerCommand);
    }

    None
}

/// What [`route`] does with a failed app client request.
#[derive(Debug)]
enum Outcome {
    RetryWithNcspot,
    /// Return this error to the caller. For a status error its response body is still
    /// readable.
    Return(ClientError),
}

/// Applies [`decide`] to an app client error.
async fn evaluate(method: &Method, url: &str, error: ClientError) -> Outcome {
    let response = match error {
        ClientError::Http(http_error) => match *http_error {
            HttpError::StatusCode(response) => response,
            other @ HttpError::Client(_) => {
                return Outcome::Return(ClientError::Http(Box::new(other)))
            }
        },
        other => return Outcome::Return(other),
    };
    let status = response.status();

    let (response, body) = if status.is_client_error() {
        read_error_body(response).await
    } else {
        (response, None)
    };

    match decide(method, url, status, body.as_ref()) {
        FallbackDecision::Fallback => {
            log_fallback(method, url, status, body.as_ref());
            Outcome::RetryWithNcspot
        }
        FallbackDecision::Return(reason) => {
            match reason {
                Reason::ServerErrorOnMutation => {
                    tracing::debug!(%method, url, %status, "Not retrying mutation on server error");
                }
                Reason::NotRetryable => {}
                Reason::PlayerError | Reason::PlayerCommand => tracing::info!(
                    %method,
                    url,
                    %status,
                    reason = ?body_reason(body.as_ref()),
                    message = ?body_message(body.as_ref()),
                    skip = ?reason,
                    "Custom Spotify Web API request failed with a non-retryable error; not retrying with ncspot client"
                ),
            }
            Outcome::Return(ClientError::Http(Box::new(HttpError::StatusCode(response))))
        }
    }
}

fn log_fallback(method: &Method, url: &str, status: StatusCode, body: Option<&ErrorBody>) {
    let kind = if status.is_server_error() {
        "server_error"
    } else {
        "client_error"
    };
    tracing::warn!(
        %method,
        url,
        %status,
        kind,
        reason = ?body_reason(body),
        message = ?body_message(body),
        "Custom Spotify Web API request failed; retrying with ncspot client"
    );
}

#[derive(Deserialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

/// The `error` object of a Spotify Web API error response.
#[derive(Deserialize, Debug)]
struct ErrorBody {
    message: Option<String>,
    reason: Option<String>,
}

fn body_reason(body: Option<&ErrorBody>) -> Option<&str> {
    body.and_then(|b| b.reason.as_deref())
}

fn body_message(body: Option<&ErrorBody>) -> Option<&str> {
    body.and_then(|b| b.message.as_deref())
}

/// Spotify player error reasons: on `me/player` endpoints these concern the user's account or
/// device, so another client ID cannot succeed. Other reasons (e.g. `QUOTA_EXCEEDED`) are client-specific.
const PLAYER_ERROR_REASONS: &[&str] = &[
    "NO_PREV_TRACK",
    "NO_NEXT_TRACK",
    "NO_SPECIFIC_TRACK",
    "ALREADY_PAUSED",
    "NOT_PAUSED",
    "NOT_PLAYING_LOCALLY",
    "NOT_PLAYING_TRACK",
    "NOT_PLAYING_CONTEXT",
    "ENDLESS_CONTEXT",
    "CONTEXT_DISALLOW",
    "ALREADY_PLAYING",
    "RATE_LIMITED",
    "REMOTE_CONTROL_DISALLOW",
    "DEVICE_NOT_CONTROLLABLE",
    "VOLUME_CONTROL_DISALLOW",
    "NO_ACTIVE_DEVICE",
    "PREMIUM_REQUIRED",
    "UNKNOWN",
];

/// Reads and parses an error response body, returning an equivalent response whose
/// body can still be read by the caller.
async fn read_error_body(response: reqwest::Response) -> (reqwest::Response, Option<ErrorBody>) {
    let status = response.status();
    let version = response.version();
    let headers = response.headers().clone();
    let url = response.url().clone();
    match response.bytes().await {
        Ok(bytes) => {
            let body = serde_json::from_slice::<ErrorEnvelope>(&bytes)
                .ok()
                .map(|envelope| envelope.error);
            (
                rebuild_response(status, version, headers, url, bytes.to_vec()),
                body,
            )
        }
        Err(err) => {
            tracing::debug!(%url, %status, "Failed to read Spotify Web API error body: {err:#}");
            (
                rebuild_response(status, version, headers, url, Vec::new()),
                None,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{decide, evaluate, ErrorBody, FallbackDecision, Outcome, Reason};
    use crate::client::middleware::rebuild_response;
    use reqwest::{header::HeaderMap, Method, StatusCode, Version};
    use rspotify::{http::HttpError, ClientError};

    use FallbackDecision::{Fallback, Return};

    fn body(message: Option<&str>, reason: Option<&str>) -> ErrorBody {
        ErrorBody {
            message: message.map(ToString::to_string),
            reason: reason.map(ToString::to_string),
        }
    }

    fn restriction() -> ErrorBody {
        body(
            Some("Player command failed: Restriction violated"),
            Some("UNKNOWN"),
        )
    }

    /// A player reason without a "Player command failed" message.
    fn premium() -> ErrorBody {
        body(Some("Premium required"), Some("PREMIUM_REQUIRED"))
    }

    fn quota() -> ErrorBody {
        body(Some("Quota exceeded"), Some("QUOTA_EXCEEDED"))
    }

    const FORBIDDEN: StatusCode = StatusCode::FORBIDDEN;

    #[test]
    fn gateway_errors_fall_back_on_get_only() {
        for status in [502, 503, 504] {
            let status = StatusCode::from_u16(status).unwrap();
            assert_eq!(decide(&Method::GET, "test", status, None), Fallback);
            for method in [Method::POST, Method::PUT, Method::DELETE] {
                assert_eq!(
                    decide(&method, "test", status, None),
                    Return(Reason::ServerErrorOnMutation),
                    "{method} {status}"
                );
            }
        }
    }

    #[test]
    fn other_server_errors_are_returned() {
        assert_eq!(
            decide(
                &Method::GET,
                "test",
                StatusCode::INTERNAL_SERVER_ERROR,
                None
            ),
            Return(Reason::NotRetryable)
        );
    }

    #[test]
    fn unauthorized_and_rate_limited_fall_back_even_on_player_commands() {
        let restriction = restriction();
        for status in [StatusCode::UNAUTHORIZED, StatusCode::TOO_MANY_REQUESTS] {
            assert_eq!(
                decide(&Method::PUT, "me/player/play", status, None),
                Fallback
            );
            assert_eq!(
                decide(&Method::PUT, "me/player/play", status, Some(&restriction)),
                Fallback
            );
        }
    }

    #[test]
    fn scope_and_registration_errors_fall_back_even_with_player_reason() {
        for body in [
            body(Some("Insufficient client scope"), None),
            body(
                Some("Check settings on developer.spotify.com/dashboard, the user may not be registered."),
                None,
            ),
            body(Some("User not registered in the Developer Dashboard"), None),
            body(
                Some("User not registered in the Developer Dashboard"),
                Some("PREMIUM_REQUIRED"),
            ),
        ] {
            assert_eq!(
                decide(&Method::PUT, "me/player/play", FORBIDDEN, Some(&body)),
                Fallback,
                "{body:?}"
            );
        }
        let scope = body(Some("Insufficient client scope"), None);
        assert_eq!(
            decide(&Method::PUT, "me/tracks", FORBIDDEN, Some(&scope)),
            Fallback
        );
    }

    #[test]
    fn player_errors_on_player_endpoints_are_returned() {
        let no_active_device = body(Some("Player command failed: No active device found"), None);
        let cases = [
            (Method::PUT, "me/player/play", restriction()),
            (Method::POST, "me/player/next", premium()),
            // Also for reads: the error concerns the account, not the client ID.
            (Method::GET, "me/player/recently-played", premium()),
            (Method::PUT, "me/player/play", no_active_device),
        ];
        for (method, url, body) in cases {
            assert_eq!(
                decide(&method, url, FORBIDDEN, Some(&body)),
                Return(Reason::PlayerError),
                "{method} {url} {body:?}"
            );
        }
    }

    #[test]
    fn player_reasons_on_other_endpoints_fall_back() {
        for body in [
            premium(),
            restriction(),
            body(Some("Forbidden"), Some("UNKNOWN")),
            quota(),
        ] {
            assert_eq!(
                decide(&Method::GET, "me/top/tracks", FORBIDDEN, Some(&body)),
                Fallback,
                "{body:?}"
            );
        }
    }

    #[test]
    fn other_client_errors_on_player_commands_are_returned() {
        let quota = quota();
        let cases = [
            (Method::PUT, "me/player/pause", FORBIDDEN, None),
            (
                Method::POST,
                "me/player/queue?uri=x",
                StatusCode::NOT_FOUND,
                None,
            ),
            (Method::PUT, "me/player/play", FORBIDDEN, Some(&quota)),
        ];
        for (method, url, status, body) in cases {
            assert_eq!(
                decide(&method, url, status, body),
                Return(Reason::PlayerCommand),
                "{method} {url} {status} {body:?}"
            );
        }
    }

    #[test]
    fn other_client_errors_fall_back() {
        let cases = [
            (Method::GET, "me/player/recently-played"),
            (Method::GET, "me/player"),
            (Method::PUT, "me/tracks"),
            (Method::POST, "test"),
            (Method::GET, "me/top/tracks"),
        ];
        for (method, url) in cases {
            assert_eq!(
                decide(&method, url, FORBIDDEN, None),
                Fallback,
                "{method} {url}"
            );
        }
    }

    fn status_error(status: u16, body: &str) -> ClientError {
        let response = rebuild_response(
            StatusCode::from_u16(status).unwrap(),
            Version::HTTP_11,
            HeaderMap::new(),
            "https://api.spotify.com/v1/test".parse().unwrap(),
            body.as_bytes().to_vec(),
        );
        ClientError::Http(Box::new(HttpError::StatusCode(response)))
    }

    #[tokio::test]
    async fn evaluate_returns_non_status_errors() {
        let outcome = evaluate(&Method::GET, "test", ClientError::InvalidToken).await;
        assert!(matches!(
            outcome,
            Outcome::Return(ClientError::InvalidToken)
        ));
    }

    #[tokio::test]
    async fn evaluate_reads_the_error_body() {
        let scope = r#"{ "error": { "status": 403, "message": "Insufficient client scope" } }"#;
        assert!(matches!(
            evaluate(&Method::PUT, "me/player/play", status_error(403, scope)).await,
            Outcome::RetryWithNcspot
        ));
        assert!(matches!(
            evaluate(&Method::GET, "test", status_error(503, "")).await,
            Outcome::RetryWithNcspot
        ));
    }

    #[tokio::test]
    async fn evaluate_returns_a_readable_response() {
        let player_error = r#"{ "error": { "status": 403,
            "message": "Player command failed: Restriction violated", "reason": "UNKNOWN" } }"#;
        let outcome = evaluate(
            &Method::PUT,
            "me/player/play",
            status_error(403, player_error),
        )
        .await;
        let Outcome::Return(ClientError::Http(http_error)) = outcome else {
            panic!("expected an HTTP error to return, got {outcome:?}");
        };
        let HttpError::StatusCode(response) = *http_error else {
            panic!("expected a status code error");
        };
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(response
            .text()
            .await
            .unwrap()
            .contains("Restriction violated"));
    }
}
