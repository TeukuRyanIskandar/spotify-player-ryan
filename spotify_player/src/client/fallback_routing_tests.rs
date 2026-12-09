//! FORK-owned: end-to-end tests of `WebApiClient` routing failed requests through
//! `fallback_policy` (its `decide` cases are unit-tested there). Included from `spotify.rs`.

use super::{tests::client, WebApiClient};
use reqwest::StatusCode;
use rspotify::{
    clients::BaseClient,
    http::{HttpError, Query},
    ClientError, ClientResult,
};
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

fn error_status(e: &ClientError) -> Option<StatusCode> {
    match e {
        ClientError::Http(error) => match error.as_ref() {
            HttpError::StatusCode(response) => Some(response.status()),
            HttpError::Client(_) => None,
        },
        _ => None,
    }
}

/// Mounts `primary` on the primary server and `fallback` on the fallback server,
/// expected once and `fallback_calls` times, then returns a client wired to both.
async fn fallback_pair(
    http_method: &str,
    endpoint: &str,
    primary: ResponseTemplate,
    fallback: ResponseTemplate,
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
        .respond_with(fallback)
        .expect(fallback_calls)
        .mount(&fallback_server)
        .await;
    let client = WebApiClient::new(
        client(&primary_server, false).await,
        Some(client(&fallback_server, true).await),
    );
    (client, primary_server, fallback_server)
}

fn ok() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_string("fallback")
}

async fn send(client: &WebApiClient, http_method: &str, endpoint: &str) -> ClientResult<String> {
    let payload = serde_json::json!({ "name": "playlist" });
    match http_method {
        "GET" => client.api_get(endpoint, &Query::new()).await,
        "POST" => client.api_post(endpoint, &payload).await,
        "PUT" => client.api_put(endpoint, &payload).await,
        _ => client.api_delete(endpoint, &payload).await,
    }
}

#[tokio::test]
async fn gateway_errors_on_get_use_fallback_once() {
    for status in [502, 503, 504] {
        let (client, _primary, _fallback) =
            fallback_pair("GET", "test", ResponseTemplate::new(status), ok(), 1).await;

        assert_eq!(
            send(&client, "GET", "test").await.unwrap(),
            "fallback",
            "status {status}"
        );
    }
}

#[tokio::test]
async fn service_unavailable_on_mutation_does_not_use_fallback() {
    for http_method in ["POST", "PUT", "DELETE"] {
        let (client, _primary, _fallback) =
            fallback_pair(http_method, "test", ResponseTemplate::new(503), ok(), 0).await;

        assert_eq!(
            error_status(&send(&client, http_method, "test").await.unwrap_err()),
            Some(StatusCode::SERVICE_UNAVAILABLE),
            "method {http_method}"
        );
    }
}

#[tokio::test]
async fn player_command_client_error_does_not_use_fallback() {
    let (client, _primary, _fallback) = fallback_pair(
        "PUT",
        "me/player/pause",
        ResponseTemplate::new(403),
        ok(),
        0,
    )
    .await;

    let error = send(&client, "PUT", "me/player/pause").await.unwrap_err();
    assert_eq!(error_status(&error), Some(StatusCode::FORBIDDEN));
}

#[tokio::test]
async fn fallback_service_unavailable_is_returned() {
    let (client, _primary, _fallback) = fallback_pair(
        "GET",
        "test",
        ResponseTemplate::new(503),
        ResponseTemplate::new(503),
        1,
    )
    .await;

    let error = send(&client, "GET", "test").await.unwrap_err();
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

    let error = send(&client, "GET", "test").await.unwrap_err();
    assert_eq!(error_status(&error), Some(StatusCode::SERVICE_UNAVAILABLE));
}

#[tokio::test]
async fn internal_server_error_is_returned_without_fallback() {
    for http_method in ["GET", "POST", "PUT", "DELETE"] {
        let (client, _primary, _fallback) =
            fallback_pair(http_method, "test", ResponseTemplate::new(500), ok(), 0).await;

        let error = send(&client, http_method, "test").await.unwrap_err();
        assert_eq!(
            error_status(&error),
            Some(StatusCode::INTERNAL_SERVER_ERROR),
            "method {http_method}"
        );
    }
}

#[tokio::test]
async fn player_error_reason_is_returned_with_a_readable_body() {
    let body = serde_json::json!({ "error": {
        "status": 403,
        "message": "Player command failed: Premium required",
        "reason": "PREMIUM_REQUIRED",
    } });
    for (http_method, endpoint) in [("PUT", "me/player/play"), ("POST", "me/player/next")] {
        let (client, _primary, _fallback) = fallback_pair(
            http_method,
            endpoint,
            ResponseTemplate::new(403).set_body_json(&body),
            ok(),
            0,
        )
        .await;

        let error = send(&client, http_method, endpoint).await.unwrap_err();
        let ClientError::Http(http_error) = error else {
            panic!("expected an HTTP error, got {error:?}");
        };
        let HttpError::StatusCode(response) = *http_error else {
            panic!("expected a status code error");
        };
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let text = response.text().await.unwrap();
        assert!(
            text.contains("PREMIUM_REQUIRED"),
            "{http_method} {endpoint}: {text}"
        );
    }
}

#[tokio::test]
async fn rate_limited_player_command_uses_fallback_once() {
    let (client, _primary, _fallback) = fallback_pair(
        "PUT",
        "me/player/play",
        ResponseTemplate::new(429).insert_header("retry-after", "0"),
        ok(),
        1,
    )
    .await;

    assert_eq!(
        send(&client, "PUT", "me/player/play").await.unwrap(),
        "fallback"
    );
}
