//! Integration tests for the sequential collection runner.
//!
//! The runner is the only place where several requests share one scope stack,
//! so these tests check the properties a single send cannot show: execution
//! order, stop-on-error, and variables written by one request being visible to
//! the next. Every request really goes over the wire to a mock server.

use apiclient_core::http::CancellationToken;
use apiclient_core::model::{
    Assertion, AssertionOperator, AssertionTarget, Collection, CollectionItem, Folder, Request,
    SecretRef, TypedValue,
};
use apiclient_core::variable::{Scope, ScopeStack};
use apiclient_ui::collection_runner::{CollectionRunResult, RunOptions, run_collection};
use apiclient_ui::runner::Engines;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn no_secret(_reference: &SecretRef) -> Option<String> {
    None
}

/// A request whose URL is `base + path`.
fn request_at(base: &str, path: &str, name: &str) -> Request {
    let mut request = Request::new(name);
    request.method = "GET".to_string();
    request.url = format!("{base}{path}");
    request
}

fn status_assertion(code: i64) -> Assertion {
    Assertion {
        id: uuid::Uuid::new_v4(),
        target: AssertionTarget::Status,
        path: None,
        operator: AssertionOperator::Eq,
        expected: TypedValue::from_json(code),
        enabled: true,
    }
}

/// Runs the collection on a blocking thread, as the GUI does.
async fn run(
    collection: Collection,
    scopes: ScopeStack,
    options: RunOptions,
) -> CollectionRunResult {
    tokio::task::spawn_blocking(move || {
        let engines = Engines::with_defaults().expect("engines");
        run_collection(&engines, &collection, &scopes, &no_secret, &options)
    })
    .await
    .expect("the collection worker must not panic")
}

/// The paths the mock server actually received, in arrival order.
async fn received_paths(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .map(|request| request.url.path().to_string())
        .collect()
}

// ---------------------------------------------------------------------------
// Order and per-request summaries
// ---------------------------------------------------------------------------

#[tokio::test]
async fn requests_run_top_to_bottom_in_one_pass() {
    let server = MockServer::start().await;
    for endpoint in ["/one", "/two", "/three"] {
        Mock::given(method("GET"))
            .and(path(endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;
    }

    let mut collection = Collection::new("顺序集合");
    for (path, name) in [("/one", "第一个"), ("/two", "第二个"), ("/three", "第三个")] {
        collection.items.push(CollectionItem::Request(request_at(
            &server.uri(),
            path,
            name,
        )));
    }

    let result = run(collection, ScopeStack::new(), RunOptions::default()).await;

    assert_eq!(result.outcomes.len(), 3);
    let names: Vec<&str> = result.outcomes.iter().map(|o| o.name.as_str()).collect();
    assert_eq!(names, ["第一个", "第二个", "第三个"]);
    assert_eq!(result.counts(), (3, 3));
    assert_eq!(
        received_paths(&server).await,
        ["/one", "/two", "/three"],
        "the wire must see them in collection order"
    );
    assert!(result.stopped_early.is_none());
}

#[tokio::test]
async fn a_failing_request_does_not_stop_the_run_by_default() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/pass"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/fail"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let mut first = request_at(&server.uri(), "/pass", "通过的");
    first.assertions = vec![status_assertion(200)];
    let mut second = request_at(&server.uri(), "/fail", "失败的");
    second.assertions = vec![status_assertion(200)];
    let mut third = request_at(&server.uri(), "/pass", "后续的");
    third.assertions = vec![status_assertion(200)];

    let mut collection = Collection::new("继续运行");
    for request in [first, second, third] {
        collection.items.push(CollectionItem::Request(request));
    }

    let result = run(collection, ScopeStack::new(), RunOptions::default()).await;

    assert_eq!(result.outcomes.len(), 3, "the runner records and continues");
    assert_eq!(result.counts(), (2, 3));
    assert!(result.outcomes[0].passed());
    assert!(
        !result.outcomes[1].passed(),
        "the 500/expects-200 request fails"
    );
    assert!(result.outcomes[2].passed());
}

// ---------------------------------------------------------------------------
// Stop on error
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stop_on_error_ends_the_run_after_the_first_failure() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/first"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/second"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/third"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut first = request_at(&server.uri(), "/first", "请求一");
    first.assertions = vec![status_assertion(200)];
    let mut second = request_at(&server.uri(), "/second", "请求二");
    second.assertions = vec![status_assertion(201)]; // the server returns 200
    let mut third = request_at(&server.uri(), "/third", "请求三");
    third.assertions = vec![status_assertion(200)];

    let mut collection = Collection::new("遇错停止");
    for request in [first, second, third] {
        collection.items.push(CollectionItem::Request(request));
    }

    let options = RunOptions {
        stop_on_error: true,
        cancel: CancellationToken::new(),
        data_file: None,
    };
    let result = run(collection, ScopeStack::new(), options).await;

    assert_eq!(result.outcomes.len(), 2, "the third request must not run");
    let reason = result.stopped_early.as_deref().unwrap_or_default();
    assert!(reason.contains("请求二"), "reason was: {reason}");
    assert_eq!(
        received_paths(&server).await,
        ["/first", "/second"],
        "nothing after the failure reaches the wire"
    );
}

// ---------------------------------------------------------------------------
// Variables flow forward
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_variable_written_by_one_request_is_visible_to_the_next() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/capture"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/users/7"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"id":7}"#))
        .mount(&server)
        .await;

    let mut scopes = ScopeStack::new();
    scopes.set(Scope::Environment, "base", server.uri());

    let mut capture = Request::new("写入 id");
    capture.url = "{{base}}/capture".to_string();
    capture.pre_request_script = Some(r#"pm.environment.set("id", "7");"#.to_string());

    let mut consume = Request::new("读取 id");
    consume.url = "{{base}}/users/{{id}}".to_string();

    let mut collection = Collection::new("变量传递");
    collection.items.push(CollectionItem::Request(capture));
    collection.items.push(CollectionItem::Request(consume));

    let result = run(collection, scopes, RunOptions::default()).await;

    assert_eq!(result.counts(), (2, 2));
    assert_eq!(
        received_paths(&server).await,
        ["/capture", "/users/7"],
        "the second request must interpolate the first request's variable"
    );
}

#[tokio::test]
async fn the_collection_script_runs_before_every_request() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tagged/t1"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut scopes = ScopeStack::new();
    scopes.set(Scope::Environment, "base", server.uri());

    let mut collection = Collection::new("集合脚本");
    collection.pre_request_script = Some(r#"pm.environment.set("tag", "t1");"#.to_string());
    for name in ["一", "二"] {
        let mut request = Request::new(name);
        request.url = "{{base}}/tagged/{{tag}}".to_string();
        collection.items.push(CollectionItem::Request(request));
    }

    let result = run(collection, scopes, RunOptions::default()).await;

    assert_eq!(result.counts(), (2, 2));
    assert_eq!(received_paths(&server).await, ["/tagged/t1", "/tagged/t1"]);
}

// ---------------------------------------------------------------------------
// Cancellation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_pre_cancelled_run_sends_nothing() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut collection = Collection::new("取消");
    collection.items.push(CollectionItem::Request(request_at(
        &server.uri(),
        "/never",
        "不会发送",
    )));

    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = run(
        collection,
        ScopeStack::new(),
        RunOptions {
            stop_on_error: false,
            cancel,
            data_file: None,
        },
    )
    .await;

    assert!(result.outcomes.is_empty());
    assert!(result.stopped_early.is_some());
    assert!(received_paths(&server).await.is_empty());
}

// ---------------------------------------------------------------------------
// Known defect, kept as an executable note
// ---------------------------------------------------------------------------

/// A request inside a folder runs, in tree order.
///
/// Defect D-06: `run_collection` walked only top-level `Request` items, so a
/// folder's requests were never sent even though the sidebar listed them. Both
/// orders now come from `model::tree`, which is why this is a plain regression
/// test rather than an ignored note.
#[tokio::test]
async fn a_request_inside_a_folder_also_runs() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/top"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/nested"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut collection = Collection::new("文件夹");
    collection.items.push(CollectionItem::Request(request_at(
        &server.uri(),
        "/top",
        "顶层",
    )));
    let mut folder = Folder::new("子文件夹");
    folder.items.push(CollectionItem::Request(request_at(
        &server.uri(),
        "/nested",
        "嵌套",
    )));
    collection.items.push(CollectionItem::Folder(folder));

    let result = run(collection, ScopeStack::new(), RunOptions::default()).await;

    assert_eq!(result.outcomes.len(), 2, "folder children must run too");
    assert_eq!(received_paths(&server).await, ["/top", "/nested"]);
}
