//! End-to-end tests for the network settings: redirects and TLS.
//!
//! The engine is built once from `Settings`, so these build one engine per
//! configuration and observe what the transport actually did. A test that only
//! inspected the struct would pass even if `with_settings` forgot to apply a
//! value — which is exactly the failure mode worth guarding.

use apiclient_core::http::{CancellationToken, HttpEngine};
use apiclient_core::model::{Request, Settings};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn request_to(url: String) -> Request {
    let mut request = Request::new("网络设置");
    request.method = "GET".to_string();
    request.url = url;
    request
}

/// Sends one request through an engine built from `settings`.
async fn status_with(settings: Settings, url: String) -> u16 {
    tokio::task::spawn_blocking(move || {
        let engine = HttpEngine::with_settings(&settings).expect("engine");
        // `send` takes a prepared request; the pipeline is the documented way
        // there, and it is what the app uses.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let request = request_to(url);
        let prepared = apiclient_core::http::prepare_request(
            &request,
            &[],
            &[],
            &apiclient_core::variable::ScopeStack::new(),
            None,
        )
        .expect("prepare");
        let response = runtime
            .block_on(engine.send(prepared, CancellationToken::new()))
            .expect("send");
        response.status
    })
    .await
    .expect("no panic")
}

#[tokio::test]
async fn following_redirects_reaches_the_final_response() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/start"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "/end"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/end"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let settings = Settings {
        follow_redirects: true,
        ..Settings::default()
    };
    let status = status_with(settings, format!("{}/start", server.uri())).await;

    assert_eq!(status, 200, "a followed redirect ends at the target");
}

#[tokio::test]
async fn disabling_redirects_shows_the_302_itself() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/start"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "/end"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/end"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let settings = Settings {
        follow_redirects: false,
        ..Settings::default()
    };
    let status = status_with(settings, format!("{}/start", server.uri())).await;

    assert_eq!(
        status, 302,
        "a disabled redirect surface must show the 3xx, not hide it"
    );
}

#[tokio::test]
async fn an_invalid_proxy_is_reported_rather_than_ignored() {
    let settings = Settings {
        proxy: "not a url".to_string(),
        ..Settings::default()
    };

    let outcome = HttpEngine::with_settings(&settings);
    assert!(
        outcome.is_err(),
        "a typed proxy that cannot be used must be an error, not a silent direct connection"
    );
}

#[tokio::test]
async fn an_empty_proxy_means_a_direct_connection() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/direct"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let settings = Settings {
        proxy: String::new(),
        ..Settings::default()
    };
    let status = status_with(settings, format!("{}/direct", server.uri())).await;

    assert_eq!(status, 200);
}

#[tokio::test]
async fn a_default_engine_still_works() {
    // The settings path must not be the only way to get a working engine.
    let engine = HttpEngine::with_defaults();
    assert!(engine.is_ok());
}
