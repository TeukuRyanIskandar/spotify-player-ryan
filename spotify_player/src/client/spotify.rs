use librespot_core::session::Session;
use maybe_async::maybe_async;
use reqwest::Method;
use rspotify::{
    clients::{BaseClient, OAuthClient},
    http::{HttpClient, HttpError, Query},
    sync::Mutex,
    AuthCodePkceSpotify, ClientError, ClientResult, Config, Credentials, OAuth, Token,
};
use serde::Deserialize;
use serde_json::Value;
use std::{fmt, sync::Arc};

use crate::{client::middleware::rebuild_response, token};

#[derive(Clone, Default)]
/// A custom Spotify client to interact with the official Spotify API server
pub struct Spotify {
    creds: Credentials,
    oauth: OAuth,
    config: Config,
    token: Arc<Mutex<Option<Token>>>,
    http: HttpClient,
    session: Arc<tokio::sync::Mutex<Option<Session>>>,
}

#[allow(clippy::missing_fields_in_debug)] // Seems like not all fields are necessary in debug
impl fmt::Debug for Spotify {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Spotify")
            .field("creds", &self.creds)
            .field("oauth", &self.oauth)
            .field("config", &self.config)
            .field("token", &self.token)
            .finish()
    }
}

impl Spotify {
    /// Create a new Spotify client
    pub fn new() -> Spotify {
        Self {
            creds: Credentials::default(),
            oauth: OAuth::default(),
            config: Config {
                token_refreshing: true,
                ..Default::default()
            },
            token: Arc::new(Mutex::new(None)),
            http: HttpClient::default(),
            session: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    pub async fn set_session(&self, session: Session) {
        *self.session.lock().await = Some(session);
    }

    pub async fn session(&self) -> Session {
        self.session
            .lock()
            .await
            .clone()
            .expect("non-empty Spotify session")
    }
}

// TODO: remove the below uses of `maybe_async` crate once
// async trait is fully supported in stable Rust.

#[maybe_async]
impl BaseClient for Spotify {
    fn get_http(&self) -> &HttpClient {
        &self.http
    }

    fn get_token(&self) -> Arc<Mutex<Option<Token>>> {
        Arc::clone(&self.token)
    }

    fn get_creds(&self) -> &Credentials {
        &self.creds
    }

    fn get_config(&self) -> &Config {
        &self.config
    }

    async fn refetch_token(&self) -> ClientResult<Option<Token>> {
        let session = self.session().await;
        let old_token = self.token.lock().await.unwrap().clone();

        if session.is_invalid() {
            tracing::error!("Failed to get a new token: invalid session");
            return Ok(old_token);
        }

        match token::get_token_rspotify(&session).await {
            Ok(token) => Ok(Some(token)),
            Err(err) => {
                tracing::error!("Failed to get a new token: {err:#}");
                Ok(old_token)
            }
        }
    }
}

/// Implement `OAuthClient` trait for `Spotify` struct
/// to allow calling methods that get/modify user's data such as
/// `current_user_playlists`, `playlist_add_items`, etc.
///
/// Because the `Spotify` client interacts with Spotify APIs
/// using an access token that is manually retrieved by
/// the `librespot::get_token` function, implementing
/// `OAuthClient::get_oauth` and `OAuthClient::request_token` is unnecessary
#[maybe_async]
impl OAuthClient for Spotify {
    fn get_oauth(&self) -> &OAuth {
        panic!("`OAuthClient::get_oauth` should never be called!")
    }

    async fn request_token(&self, _code: &str) -> ClientResult<()> {
        panic!("`OAuthClient::request_token` should never be called!")
    }
}

/// Thin wrapper over [`rspotify::AuthCodePkceSpotify`] for the Spotify Web API.
///
/// It exists solely to override `refetch_token` so that a refresh grant which
/// omits `refresh_token` preserves the previously stored refresh token instead
/// of overwriting it with `None`. Spotify stopped rotating (and now expires)
/// refresh tokens, so the refresh response no longer echoes one back.
///
/// See:
/// - <https://developer.spotify.com/blog/2026-06-18-refresh-token-expiration>
/// - <https://github.com/aome510/spotify-player/issues/1040>
#[derive(Clone, Debug, Default)]
pub(crate) struct PkceWebApiClient(AuthCodePkceSpotify);

impl PkceWebApiClient {
    pub(crate) fn new(inner: AuthCodePkceSpotify) -> Self {
        Self(inner)
    }

    pub(crate) fn get_authorize_url(
        &mut self,
        verifier_bytes: Option<usize>,
    ) -> ClientResult<String> {
        self.0.get_authorize_url(verifier_bytes)
    }
}

#[maybe_async]
impl BaseClient for PkceWebApiClient {
    fn get_http(&self) -> &HttpClient {
        self.0.get_http()
    }

    fn get_token(&self) -> Arc<Mutex<Option<Token>>> {
        self.0.get_token()
    }

    fn get_creds(&self) -> &Credentials {
        self.0.get_creds()
    }

    fn get_config(&self) -> &Config {
        self.0.get_config()
    }

    async fn refetch_token(&self) -> ClientResult<Option<Token>> {
        // Capture the current refresh token before refreshing
        let previous_refresh_token = self
            .0
            .get_token()
            .lock()
            .await
            .unwrap()
            .as_ref()
            .and_then(|token| token.refresh_token.clone());

        // Spotify's refresh response no longer includes `refresh_token`; carry the
        // previous one forward so it is not lost on the round-trip and nulled in the
        // token cache.
        let refreshed = self.0.refetch_token().await?;
        Ok(refreshed.map(|mut token| {
            if token.refresh_token.is_none() {
                token.refresh_token = previous_refresh_token;
            }
            token
        }))
    }
}

#[maybe_async]
impl OAuthClient for PkceWebApiClient {
    fn get_oauth(&self) -> &OAuth {
        self.0.get_oauth()
    }

    async fn request_token(&self, code: &str) -> ClientResult<()> {
        self.0.request_token(code).await
    }
}

/// Spotify Web API client with an optional fallback identity.
#[derive(Clone, Debug)]
pub struct WebApiClient {
    primary: PkceWebApiClient,
    fallback: Option<PkceWebApiClient>,
    ncspot_only_get_endpoints: Vec<String>,
}

impl Default for WebApiClient {
    fn default() -> Self {
        Self::new(AuthCodePkceSpotify::default(), None)
    }
}

impl WebApiClient {
    pub fn new(primary: AuthCodePkceSpotify, fallback: Option<AuthCodePkceSpotify>) -> Self {
        Self {
            primary: PkceWebApiClient::new(primary),
            fallback: fallback.map(PkceWebApiClient::new),
            ncspot_only_get_endpoints: crate::config::DEFAULT_NCSPOT_ONLY_GET_ENDPOINTS
                .iter()
                .map(ToString::to_string)
                .collect(),
        }
    }

    pub fn with_ncspot_only_get_endpoints(
        mut self,
        ncspot_only_get_endpoints: Vec<String>,
    ) -> Self {
        self.ncspot_only_get_endpoints = ncspot_only_get_endpoints;
        self
    }

    pub(crate) fn primary_mut(&mut self) -> &mut PkceWebApiClient {
        &mut self.primary
    }

    pub(crate) fn fallback_mut(&mut self) -> Option<&mut PkceWebApiClient> {
        self.fallback.as_mut()
    }

    fn ncspot(&self) -> &PkceWebApiClient {
        self.fallback.as_ref().unwrap_or(&self.primary)
    }

    fn is_ncspot_only_get(&self, url: &str) -> bool {
        self.ncspot_only_get_endpoints
            .iter()
            .any(|endpoint| url.starts_with(endpoint))
    }

    fn is_gateway_error(status: reqwest::StatusCode) -> bool {
        matches!(
            status,
            reqwest::StatusCode::BAD_GATEWAY
                | reqwest::StatusCode::SERVICE_UNAVAILABLE
                | reqwest::StatusCode::GATEWAY_TIMEOUT
        )
    }

    /// `Ok` => retry once with ncspot (with the primary's parsed error body, if read);
    /// `Err` => return this error to the caller.
    async fn fallback_decision(
        method: &Method,
        url: &str,
        error: ClientError,
    ) -> Result<(reqwest::StatusCode, Option<ErrorBody>), ClientError> {
        let response = match error {
            ClientError::Http(http_error) => match *http_error {
                HttpError::StatusCode(response) => response,
                other @ HttpError::Client(_) => return Err(ClientError::Http(Box::new(other))),
            },
            other => return Err(other),
        };
        let status = response.status();

        if Self::is_gateway_error(status) {
            // Mutations are not idempotent, so only GETs are retried on server errors.
            return if *method == Method::GET {
                Ok((status, None))
            } else {
                tracing::debug!(%method, url, %status, "Not retrying mutation on server error");
                Err(status_code_error(response))
            };
        }

        if !status.is_client_error() {
            return Err(status_code_error(response));
        }

        let (response, body) = read_error_body(response).await;
        if let Some(skip) = Self::client_error_skips_fallback(method, url, status, body.as_ref()) {
            tracing::info!(
                %method,
                url,
                %status,
                reason = ?body.as_ref().and_then(|b| b.reason.as_deref()),
                message = ?body.as_ref().and_then(|b| b.message.as_deref()),
                skip,
                "Custom Spotify Web API request failed with a non-retryable error; not retrying with ncspot client"
            );
            return Err(status_code_error(response));
        }
        Ok((status, body))
    }

    /// Returns why a 4xx from the custom client must not be retried with ncspot, or
    /// `None` if the fallback may succeed. `url` is relative to the API base (e.g. `me/player/play`).
    ///
    /// Rules, in order:
    /// 1. 401/429 fall back.
    /// 2. Scope or dev-mode registration errors fall back, even with a player reason.
    /// 3. `me/player` urls with a player reason or a "Player command failed" message skip
    ///    ("player error").
    /// 4. Non-GET `me/player` urls skip ("player command").
    /// 5. Anything else falls back.
    fn client_error_skips_fallback(
        method: &Method,
        url: &str,
        status: reqwest::StatusCode,
        body: Option<&ErrorBody>,
    ) -> Option<&'static str> {
        if matches!(
            status,
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::TOO_MANY_REQUESTS
        ) {
            return None;
        }

        let message = body.and_then(|b| b.message.as_deref()).unwrap_or_default();
        let reason = body.and_then(|b| b.reason.as_deref());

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
            return Some("player error");
        }

        // `GET me/player/...` includes library reads such as recently-played, which ncspot can serve.
        if *method != Method::GET && is_player_url {
            return Some("player command");
        }

        None
    }

    fn log_fallback(
        method: &Method,
        url: &str,
        status: reqwest::StatusCode,
        body: Option<&ErrorBody>,
    ) {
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
            reason = ?body.and_then(|b| b.reason.as_deref()),
            message = ?body.and_then(|b| b.message.as_deref()),
            "Custom Spotify Web API request failed; retrying with ncspot client"
        );
    }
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

fn status_code_error(response: reqwest::Response) -> ClientError {
    ClientError::Http(Box::new(HttpError::StatusCode(response)))
}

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

#[maybe_async]
impl BaseClient for WebApiClient {
    fn get_http(&self) -> &HttpClient {
        self.primary.get_http()
    }

    fn get_token(&self) -> Arc<Mutex<Option<Token>>> {
        self.primary.get_token()
    }

    fn get_creds(&self) -> &Credentials {
        self.primary.get_creds()
    }

    fn get_config(&self) -> &Config {
        self.primary.get_config()
    }

    async fn refetch_token(&self) -> ClientResult<Option<Token>> {
        self.primary.refetch_token().await
    }

    async fn api_get(&self, url: &str, payload: &Query<'_>) -> ClientResult<String> {
        if self.is_ncspot_only_get(url) {
            return self.ncspot().api_get(url, payload).await;
        }

        match self.primary.api_get(url, payload).await {
            Err(error) => match &self.fallback {
                Some(fallback) => {
                    let (status, body) = Self::fallback_decision(&Method::GET, url, error).await?;
                    Self::log_fallback(&Method::GET, url, status, body.as_ref());
                    fallback.api_get(url, payload).await
                }
                None => Err(error),
            },
            ok => ok,
        }
    }

    async fn api_post(&self, url: &str, payload: &Value) -> ClientResult<String> {
        match self.primary.api_post(url, payload).await {
            Err(error) => match &self.fallback {
                Some(fallback) => {
                    let (status, body) = Self::fallback_decision(&Method::POST, url, error).await?;
                    Self::log_fallback(&Method::POST, url, status, body.as_ref());
                    fallback.api_post(url, payload).await
                }
                None => Err(error),
            },
            ok => ok,
        }
    }

    async fn api_put(&self, url: &str, payload: &Value) -> ClientResult<String> {
        match self.primary.api_put(url, payload).await {
            Err(error) => match &self.fallback {
                Some(fallback) => {
                    let (status, body) = Self::fallback_decision(&Method::PUT, url, error).await?;
                    Self::log_fallback(&Method::PUT, url, status, body.as_ref());
                    fallback.api_put(url, payload).await
                }
                None => Err(error),
            },
            ok => ok,
        }
    }

    async fn api_delete(&self, url: &str, payload: &Value) -> ClientResult<String> {
        match self.primary.api_delete(url, payload).await {
            Err(error) => match &self.fallback {
                Some(fallback) => {
                    let (status, body) =
                        Self::fallback_decision(&Method::DELETE, url, error).await?;
                    Self::log_fallback(&Method::DELETE, url, status, body.as_ref());
                    fallback.api_delete(url, payload).await
                }
                None => Err(error),
            },
            ok => ok,
        }
    }
}

#[maybe_async]
impl OAuthClient for WebApiClient {
    fn get_oauth(&self) -> &OAuth {
        self.primary.get_oauth()
    }

    async fn request_token(&self, code: &str) -> ClientResult<()> {
        self.primary.request_token(code).await
    }
}

#[cfg(test)]
mod tests {
    use super::{ErrorBody, WebApiClient};
    use crate::client::middleware::SpotifyApiMiddleware;
    use reqwest::{Method, StatusCode};
    use rspotify::{
        clients::BaseClient,
        http::{HttpError, Query},
        AuthCodePkceSpotify, ClientError, ClientResult, Config, Credentials, OAuth, Token,
    };
    use std::{collections::HashSet, sync::Arc};
    use wiremock::{
        matchers::{header, method, path},
        Mock, MockServer, Request, Respond, ResponseTemplate,
    };

    #[derive(Clone)]
    struct RateLimitThenOk {
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Respond for RateLimitThenOk {
        fn respond(&self, _request: &Request) -> ResponseTemplate {
            if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                ResponseTemplate::new(429).insert_header("retry-after", "0")
            } else {
                ResponseTemplate::new(200).set_body_string("fallback")
            }
        }
    }

    async fn client_with_token(
        server: &MockServer,
        with_middleware: bool,
        access_token: &str,
    ) -> AuthCodePkceSpotify {
        let config = Config {
            api_base_url: format!("{}/v1", server.uri()),
            ..Default::default()
        };
        let client = AuthCodePkceSpotify::with_config(
            Credentials::new_pkce("client-id"),
            OAuth::default(),
            config.clone(),
        );
        let client = if with_middleware {
            client.with_middleware(SpotifyApiMiddleware::new(&config.api_base_url, 1).unwrap())
        } else {
            client
        };
        *client.get_token().lock().await.unwrap() = Some(Token {
            access_token: access_token.to_string(),
            expires_in: chrono::Duration::hours(1),
            expires_at: Some(chrono::Utc::now() + chrono::Duration::hours(1)),
            scopes: HashSet::new(),
            refresh_token: Some("refresh-token".to_string()),
        });
        client
    }

    async fn client(server: &MockServer, with_middleware: bool) -> AuthCodePkceSpotify {
        client_with_token(server, with_middleware, "access-token").await
    }

    fn error_status(e: &ClientError) -> Option<StatusCode> {
        match e {
            ClientError::Http(error) => match error.as_ref() {
                HttpError::StatusCode(response) => Some(response.status()),
                HttpError::Client(_) => None,
            },
            _ => None,
        }
    }

    #[tokio::test]
    async fn successful_primary_request_does_not_use_fallback() {
        let primary_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/test"))
            .respond_with(ResponseTemplate::new(200).set_body_string("primary"))
            .expect(1)
            .mount(&primary_server)
            .await;
        let fallback_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/test"))
            .respond_with(ResponseTemplate::new(200).set_body_string("fallback"))
            .expect(0)
            .mount(&fallback_server)
            .await;

        let client = WebApiClient::new(
            client(&primary_server, false).await,
            Some(client(&fallback_server, true).await),
        );

        assert_eq!(
            client.api_get("test", &Query::new()).await.unwrap(),
            "primary"
        );
    }

    /// Only gateway errors (502/503/504) qualify for the ncspot fallback.
    #[tokio::test]
    async fn internal_server_error_does_not_use_fallback() {
        let primary_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/test"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&primary_server)
            .await;
        let fallback_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/test"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&fallback_server)
            .await;

        let client = WebApiClient::new(
            client(&primary_server, false).await,
            Some(client(&fallback_server, true).await),
        );

        let err = client.api_get("test", &Query::new()).await.unwrap_err();
        assert_eq!(error_status(&err), Some(StatusCode::INTERNAL_SERVER_ERROR));
    }

    #[tokio::test]
    async fn gateway_errors_on_get_use_fallback_once() {
        for status in [502, 503, 504] {
            let primary_server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/test"))
                .respond_with(ResponseTemplate::new(status))
                .expect(1)
                .mount(&primary_server)
                .await;
            let fallback_server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/test"))
                .respond_with(ResponseTemplate::new(200).set_body_string("fallback"))
                .expect(1)
                .mount(&fallback_server)
                .await;

            let client = WebApiClient::new(
                client(&primary_server, false).await,
                Some(client(&fallback_server, true).await),
            );

            assert_eq!(
                client.api_get("test", &Query::new()).await.unwrap(),
                "fallback",
                "status {status}"
            );
        }
    }

    #[tokio::test]
    async fn service_unavailable_on_mutation_does_not_use_fallback() {
        for http_method in ["POST", "PUT", "DELETE"] {
            let primary_server = MockServer::start().await;
            Mock::given(method(http_method))
                .and(path("/v1/test"))
                .respond_with(ResponseTemplate::new(503))
                .expect(1)
                .mount(&primary_server)
                .await;
            let fallback_server = MockServer::start().await;
            Mock::given(method(http_method))
                .and(path("/v1/test"))
                .respond_with(ResponseTemplate::new(200).set_body_string("fallback"))
                .expect(0)
                .mount(&fallback_server)
                .await;

            let client = WebApiClient::new(
                client(&primary_server, false).await,
                Some(client(&fallback_server, true).await),
            );

            let payload = serde_json::json!({ "name": "playlist" });
            let result = match http_method {
                "POST" => client.api_post("test", &payload).await,
                "PUT" => client.api_put("test", &payload).await,
                _ => client.api_delete("test", &payload).await,
            };

            assert_eq!(
                error_status(&result.unwrap_err()),
                Some(StatusCode::SERVICE_UNAVAILABLE),
                "method {http_method}"
            );
        }
    }

    #[tokio::test]
    async fn fallback_service_unavailable_is_returned() {
        let primary_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/test"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&primary_server)
            .await;
        let fallback_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/test"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&fallback_server)
            .await;

        let client = WebApiClient::new(
            client(&primary_server, false).await,
            Some(client(&fallback_server, true).await),
        );

        let error = client.api_get("test", &Query::new()).await.unwrap_err();
        assert_eq!(error_status(&error), Some(StatusCode::SERVICE_UNAVAILABLE));
    }

    #[tokio::test]
    async fn service_unavailable_without_fallback_client_is_returned() {
        let primary_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/test"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&primary_server)
            .await;

        let client = WebApiClient::new(client(&primary_server, false).await, None);

        let error = client.api_get("test", &Query::new()).await.unwrap_err();
        assert_eq!(error_status(&error), Some(StatusCode::SERVICE_UNAVAILABLE));
    }

    #[tokio::test]
    async fn custom_rate_limit_falls_back_before_ncspot_retries() {
        let primary_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/test"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
            .expect(1)
            .mount(&primary_server)
            .await;
        let fallback_server = MockServer::start().await;
        let fallback_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        Mock::given(method("GET"))
            .and(path("/v1/test"))
            .respond_with(RateLimitThenOk {
                calls: Arc::clone(&fallback_calls),
            })
            .mount(&fallback_server)
            .await;

        let client = WebApiClient::new(
            client(&primary_server, false).await,
            Some(client(&fallback_server, true).await),
        );

        assert_eq!(
            client.api_get("test", &Query::new()).await.unwrap(),
            "fallback"
        );
        assert_eq!(fallback_calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn client_error_on_mutation_uses_fallback_once() {
        let primary_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/test"))
            .respond_with(ResponseTemplate::new(403))
            .expect(1)
            .mount(&primary_server)
            .await;
        let fallback_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/test"))
            .respond_with(ResponseTemplate::new(200).set_body_string("fallback"))
            .expect(1)
            .mount(&fallback_server)
            .await;

        let client = WebApiClient::new(
            client(&primary_server, false).await,
            Some(client(&fallback_server, true).await),
        );

        assert_eq!(
            client
                .api_post("test", &serde_json::json!({ "name": "playlist" }))
                .await
                .unwrap(),
            "fallback"
        );
    }

    #[tokio::test]
    async fn api_get_uses_fallback_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/test"))
            .and(header("authorization", "Bearer primary-token"))
            .respond_with(ResponseTemplate::new(403))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/test"))
            .and(header("authorization", "Bearer fallback-token"))
            .respond_with(ResponseTemplate::new(200).set_body_string("fallback"))
            .expect(1)
            .mount(&server)
            .await;

        let client = WebApiClient::new(
            client_with_token(&server, false, "primary-token").await,
            Some(client_with_token(&server, true, "fallback-token").await),
        );

        assert_eq!(
            client.api_get("test", &Query::new()).await.unwrap(),
            "fallback"
        );
    }

    #[tokio::test]
    async fn configured_endpoint_prefix_uses_ncspot_without_calling_primary() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/artists/artist-id"))
            .and(header("authorization", "Bearer primary-token"))
            .respond_with(ResponseTemplate::new(200).set_body_string("primary"))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/artists/artist-id"))
            .and(header("authorization", "Bearer fallback-token"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ncspot"))
            .expect(1)
            .mount(&server)
            .await;

        let client = WebApiClient::new(
            client_with_token(&server, false, "primary-token").await,
            Some(client_with_token(&server, true, "fallback-token").await),
        )
        .with_ncspot_only_get_endpoints(vec!["artists/".to_string()]);

        assert_eq!(
            client
                .api_get("artists/artist-id", &Query::new())
                .await
                .unwrap(),
            "ncspot"
        );
    }

    #[tokio::test]
    async fn current_user_playlists_uses_ncspot_without_calling_primary() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/me/playlists"))
            .and(header("authorization", "Bearer primary-token"))
            .respond_with(ResponseTemplate::new(200).set_body_string("primary"))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/me/playlists"))
            .and(header("authorization", "Bearer fallback-token"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ncspot"))
            .expect(1)
            .mount(&server)
            .await;

        let client = WebApiClient::new(
            client_with_token(&server, false, "primary-token").await,
            Some(client_with_token(&server, true, "fallback-token").await),
        );

        assert_eq!(
            client.api_get("me/playlists", &Query::new()).await.unwrap(),
            "ncspot"
        );
    }

    fn player_error_body(message: &str, reason: &str) -> serde_json::Value {
        serde_json::json!({ "error": { "status": 403, "message": message, "reason": reason } })
    }

    /// Mounts `primary` on the primary server and a 200 on the fallback server expected
    /// `fallback_calls` times, then returns a client wired to both.
    async fn fallback_pair(
        http_method: &str,
        endpoint: &str,
        primary: ResponseTemplate,
        fallback_calls: u64,
    ) -> (WebApiClient, MockServer, MockServer) {
        let primary_server = MockServer::start().await;
        Mock::given(method(http_method))
            .and(path(format!("/v1/{endpoint}")))
            .respond_with(primary)
            .expect(1)
            .mount(&primary_server)
            .await;
        let fallback_server = MockServer::start().await;
        Mock::given(method(http_method))
            .and(path(format!("/v1/{endpoint}")))
            .respond_with(ResponseTemplate::new(200).set_body_string("fallback"))
            .expect(fallback_calls)
            .mount(&fallback_server)
            .await;
        let client = WebApiClient::new(
            client(&primary_server, false).await,
            Some(client(&fallback_server, true).await),
        );
        (client, primary_server, fallback_server)
    }

    async fn send(
        client: &WebApiClient,
        http_method: &str,
        endpoint: &str,
    ) -> ClientResult<String> {
        let payload = serde_json::json!({});
        match http_method {
            "GET" => client.api_get(endpoint, &Query::new()).await,
            "POST" => client.api_post(endpoint, &payload).await,
            "PUT" => client.api_put(endpoint, &payload).await,
            _ => client.api_delete(endpoint, &payload).await,
        }
    }

    #[tokio::test]
    async fn player_error_reason_skips_fallback() {
        let (client, _primary, _fallback) = fallback_pair(
            "PUT",
            "me/player/play",
            ResponseTemplate::new(403).set_body_json(player_error_body(
                "Player command failed: Restriction violated",
                "UNKNOWN",
            )),
            0,
        )
        .await;

        let error = send(&client, "PUT", "me/player/play").await.unwrap_err();
        let ClientError::Http(http_error) = error else {
            panic!("expected an HTTP error, got {error:?}");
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

    #[tokio::test]
    async fn premium_required_skips_fallback() {
        let (client, _primary, _fallback) = fallback_pair(
            "POST",
            "me/player/next",
            ResponseTemplate::new(403).set_body_json(player_error_body(
                "Player command failed: Premium required",
                "PREMIUM_REQUIRED",
            )),
            0,
        )
        .await;

        let error = send(&client, "POST", "me/player/next").await.unwrap_err();
        assert_eq!(error_status(&error), Some(StatusCode::FORBIDDEN));
    }

    #[tokio::test]
    async fn player_command_empty_body_skips_fallback() {
        let (client, _primary, _fallback) =
            fallback_pair("PUT", "me/player/pause", ResponseTemplate::new(403), 0).await;

        let error = send(&client, "PUT", "me/player/pause").await.unwrap_err();
        assert_eq!(error_status(&error), Some(StatusCode::FORBIDDEN));
    }

    #[tokio::test]
    async fn player_read_still_falls_back() {
        let (client, _primary, _fallback) = fallback_pair(
            "GET",
            "me/player/recently-played",
            ResponseTemplate::new(403),
            1,
        )
        .await;

        assert_eq!(
            send(&client, "GET", "me/player/recently-played")
                .await
                .unwrap(),
            "fallback"
        );
    }

    #[tokio::test]
    async fn player_command_401_and_429_fall_back() {
        for primary in [
            ResponseTemplate::new(401),
            ResponseTemplate::new(429).insert_header("retry-after", "0"),
        ] {
            let (client, _primary, _fallback) =
                fallback_pair("PUT", "me/player/play", primary, 1).await;

            assert_eq!(
                send(&client, "PUT", "me/player/play").await.unwrap(),
                "fallback"
            );
        }
    }

    #[tokio::test]
    async fn insufficient_scope_falls_back() {
        let (client, _primary, _fallback) = fallback_pair(
            "PUT",
            "me/tracks",
            ResponseTemplate::new(403).set_body_json(
                serde_json::json!({ "error": { "status": 403, "message": "Insufficient client scope" } }),
            ),
            1,
        )
        .await;

        assert_eq!(send(&client, "PUT", "me/tracks").await.unwrap(), "fallback");
    }

    #[tokio::test]
    async fn user_not_registered_falls_back_on_player_command() {
        let (client, _primary, _fallback) = fallback_pair(
            "PUT",
            "me/player/play",
            ResponseTemplate::new(403).set_body_json(serde_json::json!({ "error": {
                "status": 403,
                "message": "Check settings on developer.spotify.com/dashboard, the user may not be registered."
            } })),
            1,
        )
        .await;

        assert_eq!(
            send(&client, "PUT", "me/player/play").await.unwrap(),
            "fallback"
        );
    }

    #[tokio::test]
    async fn unknown_reason_falls_back() {
        let (client, _primary, _fallback) = fallback_pair(
            "GET",
            "me/top/tracks",
            ResponseTemplate::new(403)
                .set_body_json(player_error_body("Quota exceeded", "QUOTA_EXCEEDED")),
            1,
        )
        .await;

        assert_eq!(
            send(&client, "GET", "me/top/tracks").await.unwrap(),
            "fallback"
        );
    }

    #[tokio::test]
    async fn player_reason_on_non_player_endpoint_falls_back() {
        let (client, _primary, _fallback) = fallback_pair(
            "GET",
            "me/top/tracks",
            ResponseTemplate::new(403).set_body_json(player_error_body("Forbidden", "UNKNOWN")),
            1,
        )
        .await;

        assert_eq!(
            send(&client, "GET", "me/top/tracks").await.unwrap(),
            "fallback"
        );
    }

    #[test]
    fn client_error_skips_fallback_classification() {
        // (method, url, status, body, expected skip reason)
        type Case<'a> = (
            Method,
            &'a str,
            StatusCode,
            Option<&'a ErrorBody>,
            Option<&'a str>,
        );
        let body = |message: Option<&str>, reason: Option<&str>| ErrorBody {
            message: message.map(ToString::to_string),
            reason: reason.map(ToString::to_string),
        };
        let restriction = body(
            Some("Player command failed: Restriction violated"),
            Some("UNKNOWN"),
        );
        let premium = body(Some("Premium required"), Some("PREMIUM_REQUIRED"));
        let no_reason_player = body(Some("Player command failed: No active device found"), None);
        let scope = body(Some("Insufficient client scope"), None);
        let not_registered = body(
            Some("Check settings on developer.spotify.com/dashboard, the user may not be registered."),
            None,
        );
        let not_registered_short =
            body(Some("User not registered in the Developer Dashboard"), None);
        let not_registered_player_reason = body(
            Some("User not registered in the Developer Dashboard"),
            Some("PREMIUM_REQUIRED"),
        );
        let quota = body(Some("Quota exceeded"), Some("QUOTA_EXCEEDED"));
        let forbidden = StatusCode::FORBIDDEN;

        let cases: &[Case] = &[
            (
                Method::PUT,
                "me/player/play",
                forbidden,
                Some(&restriction),
                Some("player error"),
            ),
            (
                Method::GET,
                "me/top/tracks",
                forbidden,
                Some(&premium),
                None,
            ),
            (
                Method::GET,
                "me/top/tracks",
                forbidden,
                Some(&restriction),
                None,
            ),
            (
                Method::GET,
                "me/player/recently-played",
                forbidden,
                Some(&premium),
                Some("player error"),
            ),
            (
                Method::PUT,
                "me/player/play",
                forbidden,
                Some(&no_reason_player),
                Some("player error"),
            ),
            (
                Method::PUT,
                "me/player/play",
                StatusCode::UNAUTHORIZED,
                Some(&restriction),
                None,
            ),
            (
                Method::PUT,
                "me/player/play",
                StatusCode::TOO_MANY_REQUESTS,
                None,
                None,
            ),
            (Method::PUT, "me/player/play", forbidden, Some(&scope), None),
            (
                Method::PUT,
                "me/player/play",
                forbidden,
                Some(&not_registered),
                None,
            ),
            (
                Method::PUT,
                "me/player/play",
                forbidden,
                Some(&not_registered_short),
                None,
            ),
            (
                Method::PUT,
                "me/player/play",
                forbidden,
                Some(&not_registered_player_reason),
                None,
            ),
            (
                Method::PUT,
                "me/player/pause",
                forbidden,
                None,
                Some("player command"),
            ),
            (
                Method::POST,
                "me/player/queue?uri=x",
                StatusCode::NOT_FOUND,
                None,
                Some("player command"),
            ),
            (
                Method::PUT,
                "me/player/play",
                forbidden,
                Some(&quota),
                Some("player command"),
            ),
            (
                Method::GET,
                "me/player/recently-played",
                forbidden,
                None,
                None,
            ),
            (Method::GET, "me/player", forbidden, None, None),
            (Method::PUT, "me/tracks", forbidden, None, None),
            (Method::POST, "test", forbidden, None, None),
            (Method::GET, "me/top/tracks", forbidden, Some(&quota), None),
        ];

        for (method, url, status, body, expected) in cases {
            assert_eq!(
                WebApiClient::client_error_skips_fallback(method, url, *status, *body),
                *expected,
                "{method} {url} {status} {body:?}"
            );
        }
    }
}
