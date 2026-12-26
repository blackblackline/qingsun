//! End-to-end proof that a `Set-Cookie` header reaches the cookies panel.
//!
//! The unit tests build a `Response` by hand. This one makes a real exchange:
//! without it, nothing would catch the transport dropping the header, or the
//! cookie parser keying on a different field than the panel reads.

use apiclient_core::http::CancellationToken;
use apiclient_core::model::{Request, SecretRef};
use apiclient_core::variable::ScopeStack;
use apiclient_ui::panels::cookies_panel;
use apiclient_ui::runner::{Engines, SendJob};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn run(request: Request) -> apiclient_core::model::Response {
    tokio::task::spawn_blocking(move || {
        let engines = Engines::with_defaults().expect("engines");
        let job = SendJob {
            request,
            collection_script: None,
            collection: None,
            folders: Vec::new(),
            scopes: ScopeStack::new(),
            cancel: CancellationToken::new(),
        };
        let resolver = |_reference: &SecretRef| None;
        let (summary, _scopes) = apiclient_ui::runner::execute_with_state(&engines, job, &resolver);
        summary.http.expect("the mock server must answer")
    })
    .await
    .expect("the send worker must not panic")
}

#[tokio::test]
async fn a_set_cookie_header_is_visible_in_the_panel() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Set-Cookie", "session=abc123; Path=/; HttpOnly"),
        )
        .mount(&server)
        .await;

    let mut request = Request::new("登录");
    request.method = "GET".to_string();
    request.url = format!("{}/login", server.uri());

    let response = run(request).await;
    let rows = cookies_panel::cookie_rows(&response);

    assert_eq!(rows.len(), 1, "one Set-Cookie header is one cookie");
    assert_eq!(rows[0].key, "session");
    assert_eq!(rows[0].value, "abc123");
}

#[tokio::test]
async fn several_cookies_are_all_listed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/multi"))
        .respond_with(
            ResponseTemplate::new(200)
                // `insert_header` uses HeaderMap::insert, which replaces a
                // same-named header; a second Set-Cookie needs `append_header`.
                .append_header("Set-Cookie", "a=1; Path=/")
                .append_header("Set-Cookie", "b=2; Path=/"),
        )
        .mount(&server)
        .await;

    let mut request = Request::new("两个 cookie");
    request.method = "GET".to_string();
    request.url = format!("{}/multi", server.uri());

    let response = run(request).await;
    let rows = cookies_panel::cookie_rows(&response);

    assert_eq!(rows.len(), 2, "two headers are two cookies");
    let names: Vec<&str> = rows.iter().map(|row| row.key.as_str()).collect();
    assert!(names.contains(&"a"));
    assert!(names.contains(&"b"));
}

#[tokio::test]
async fn a_response_without_cookies_yields_no_rows() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/none"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;

    let mut request = Request::new("没有 cookie");
    request.method = "GET".to_string();
    request.url = format!("{}/none", server.uri());

    let response = run(request).await;
    assert!(cookies_panel::cookie_rows(&response).is_empty());
}
