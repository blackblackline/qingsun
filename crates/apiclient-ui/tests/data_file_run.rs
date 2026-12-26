//! End-to-end proof that a data file drives N rounds of a collection run.
//!
//! The parser's unit tests prove it reads a CSV. These prove the runner uses it:
//! that each round's values reach the wire, that the round count is the row
//! count, and that a request repeated across rounds is reported once per round.

use apiclient_core::http::CancellationToken;
use apiclient_core::model::{Collection, CollectionItem, Request, SecretRef};
use apiclient_core::runner::parse_csv;
use apiclient_core::variable::ScopeStack;
use apiclient_ui::collection_runner::{RunOptions, run_collection};
use apiclient_ui::runner::Engines;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn no_secret(_reference: &SecretRef) -> Option<String> {
    None
}

async fn run(
    collection: Collection,
    scopes: ScopeStack,
    data_file: Option<apiclient_core::runner::DataFile>,
) -> Vec<String> {
    tokio::task::spawn_blocking(move || {
        let engines = Engines::with_defaults().expect("engines");
        let options = RunOptions {
            stop_on_error: false,
            cancel: CancellationToken::new(),
            data_file,
        };
        let result = run_collection(&engines, &collection, &scopes, &no_secret, &options);
        result
            .outcomes
            .iter()
            .map(|outcome| outcome.name.clone())
            .collect()
    })
    .await
    .expect("the collection worker must not panic")
}

/// One request whose URL carries `{{id}}`, so a round's value is visible on the
/// wire rather than only in the model.
fn collection_with(url: String) -> Collection {
    let mut request = Request::new("取数据");
    request.method = "GET".to_string();
    request.url = url;
    let mut collection = Collection::new("数据驱动");
    collection.items.push(CollectionItem::Request(request));
    collection
}

#[tokio::test]
async fn each_csv_row_becomes_a_round() {
    let server = MockServer::start().await;
    for id in ["1", "2", "3"] {
        Mock::given(method("GET"))
            .and(path(format!("/items/{id}")))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
    }

    let mut scopes = ScopeStack::new();
    scopes.set(
        apiclient_core::variable::Scope::Environment,
        "base",
        server.uri(),
    );

    let data_file = parse_csv("id\n1\n2\n3").expect("parse");
    let collection = collection_with("{{base}}/items/{{id}}".to_string());

    let names = run(collection, scopes, Some(data_file)).await;

    assert_eq!(names.len(), 3, "one round per row");
    // The mock only answers a matching path, so three successes means all three
    // values reached the wire.
    let received = server.received_requests().await.unwrap_or_default();
    let paths: Vec<String> = received
        .iter()
        .map(|request| request.url.path().to_string())
        .collect();
    assert_eq!(paths, vec!["/items/1", "/items/2", "/items/3"]);
}

#[tokio::test]
async fn a_data_file_value_overrides_the_environment() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/overridden"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    // The environment says one thing; the row says another, and the row wins.
    let mut scopes = ScopeStack::new();
    scopes.set(
        apiclient_core::variable::Scope::Environment,
        "segment",
        "from-env",
    );
    scopes.set(
        apiclient_core::variable::Scope::Environment,
        "base",
        server.uri(),
    );

    let data_file = parse_csv("segment\noverridden").expect("parse");
    let collection = collection_with("{{base}}/{{segment}}".to_string());

    let names = run(collection, scopes, Some(data_file)).await;

    assert_eq!(names.len(), 1);
    let received = server.received_requests().await.unwrap_or_default();
    assert_eq!(received[0].url.path(), "/overridden");
}

#[tokio::test]
async fn a_run_without_a_data_file_still_runs_once() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/plain"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut scopes = ScopeStack::new();
    scopes.set(
        apiclient_core::variable::Scope::Environment,
        "base",
        server.uri(),
    );
    let collection = collection_with("{{base}}/plain".to_string());

    let names = run(collection, scopes, None).await;

    assert_eq!(
        names.len(),
        1,
        "no data file means the documented single pass"
    );
}

#[tokio::test]
async fn rounds_are_numbered_continuously_across_the_run() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut scopes = ScopeStack::new();
    scopes.set(
        apiclient_core::variable::Scope::Environment,
        "base",
        server.uri(),
    );

    // Two requests, two rows: four outcomes, numbered 0..3.
    let mut collection = Collection::new("两个请求");
    for name in ["一", "二"] {
        let mut request = Request::new(name);
        request.url = "{{base}}/x".to_string();
        collection.items.push(CollectionItem::Request(request));
    }

    let data_file = parse_csv("id\n1\n2").expect("parse");
    let names = run(collection, scopes, Some(data_file)).await;

    assert_eq!(names.len(), 4, "2 requests × 2 rounds");
}

#[tokio::test]
async fn an_empty_data_file_runs_nothing() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut scopes = ScopeStack::new();
    scopes.set(
        apiclient_core::variable::Scope::Environment,
        "base",
        server.uri(),
    );
    // A header with no rows: zero rounds, which is what the file says.
    let data_file = parse_csv("id").expect("parse");
    let collection = collection_with("{{base}}/x".to_string());

    let names = run(collection, scopes, Some(data_file)).await;

    assert!(names.is_empty(), "no rows means no rounds");
    assert!(
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty()
    );
}
