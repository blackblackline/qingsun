//! End-to-end tests for the send path: the model → core pipeline → wire.
//!
//! These are the tests that would have caught the original bugs — the method
//! could not be changed from the UI, and a form body was silently dropped on
//! its way to the model. A mock server records what actually arrived, so a
//! test failure means the bytes were wrong, not that a field looked right.

use apiclient_core::model::{Body, BodyMode, KeyValue, Request};
use apiclient_core::variable::ScopeStack;
use wiremock::matchers::{body_string, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use apiclient_ui::runner::{Engines, SendJob};

/// A request with the given method, url and body.
fn request_with(method: &str, url: &str, body: Option<Body>) -> Request {
    let mut request = Request::new("测试请求");
    request.method = method.to_string();
    request.url = url.to_string();
    request.body = body;
    request
}

/// Runs one request against the mock server and returns the response text.
///
/// The send path is synchronous by design (it owns its own tokio runtime), so
/// it runs on a blocking thread: calling it straight from an async test would
/// nest one runtime inside another, which tokio forbids.
async fn send(request: Request) -> (u16, String) {
    tokio::task::spawn_blocking(move || {
        let engines = Engines::with_defaults().expect("engines");
        let job = SendJob {
            request,
            collection_script: None,
            // No tree in hand: these tests exercise the request itself.
            collection: None,
            folders: Vec::new(),
            scopes: ScopeStack::new(),
            cancel: apiclient_core::http::CancellationToken::new(),
        };
        let summary = apiclient_ui::runner::execute(
            &engines,
            job,
            &|_reference: &apiclient_core::model::SecretRef| None,
        );
        let response = summary.http.expect("the mock server must answer");
        (response.status, response.body_text)
    })
    .await
    .expect("the send worker must not panic")
}

#[tokio::test]
async fn a_post_request_reaches_the_server_with_its_json_body() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/users"))
        .and(header("content-type", "application/json"))
        .and(body_string(r#"{"name":"Ada"}"#))
        .respond_with(ResponseTemplate::new(201).set_body_string(r#"{"id":7}"#))
        .mount(&server)
        .await;

    let body = Body {
        mode: BodyMode::Raw,
        raw: r#"{"name":"Ada"}"#.to_string(),
        ..Body::default()
    };
    let mut request = request_with("POST", &format!("{}/users", server.uri()), Some(body));
    request
        .headers
        .push(KeyValue::new("Content-Type", "application/json"));

    let (status, body_text) = send(request).await;
    assert_eq!(status, 201);
    assert_eq!(body_text, r#"{"id":7}"#);
}

#[tokio::test]
async fn a_put_request_reaches_the_server() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/users/7"))
        .respond_with(ResponseTemplate::new(200).set_body_string("updated"))
        .mount(&server)
        .await;

    let request = request_with("PUT", &format!("{}/users/7", server.uri()), None);
    let (status, body_text) = send(request).await;
    assert_eq!(status, 200);
    assert_eq!(body_text, "updated");
}

#[tokio::test]
async fn a_delete_request_reaches_the_server() {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/users/7"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    let request = request_with("DELETE", &format!("{}/users/7", server.uri()), None);
    let (status, _) = send(request).await;
    assert_eq!(status, 204);
}

#[tokio::test]
async fn a_form_body_is_encoded_as_url_encoded_pairs() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/form"))
        .and(header("content-type", "application/x-www-form-urlencoded"))
        .and(body_string("user=ada&city=London"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;

    let body = Body {
        mode: BodyMode::UrlEncoded,
        url_encoded: vec![
            KeyValue::new("user", "ada"),
            KeyValue::new("city", "London"),
        ],
        ..Body::default()
    };
    let mut request = request_with("POST", &format!("{}/form", server.uri()), Some(body));
    request.headers.push(KeyValue::new(
        "Content-Type",
        "application/x-www-form-urlencoded",
    ));

    let (status, body_text) = send(request).await;
    assert_eq!(status, 200);
    assert_eq!(body_text, "ok");
}

#[tokio::test]
async fn a_disabled_form_row_is_not_sent() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_string("keep=1"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;

    let mut dropped = KeyValue::new("drop", "2");
    dropped.enabled = false;
    let body = Body {
        mode: BodyMode::UrlEncoded,
        url_encoded: vec![KeyValue::new("keep", "1"), dropped],
        ..Body::default()
    };
    let request = request_with("POST", &format!("{}/form", server.uri()), Some(body));

    let (status, _) = send(request).await;
    assert_eq!(status, 200);
}
