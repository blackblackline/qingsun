//! Integration tests for the assertion half of the run pipeline.
//!
//! Core's `tests/assertions.rs` feeds `evaluate()` fabricated [`Response`]
//! values: it tests the judging rules in isolation. These tests do the
//! opposite — a real HTTP exchange against a mock server, then the same
//! `execute_with_state` entry point the GUI calls — so they fail if the values
//! `reqwest` actually delivers (header casing, body bytes, measured time) stop
//! matching what the judging rules expect.

use apiclient_core::assertion::RunSummary;
use apiclient_core::http::CancellationToken;
use apiclient_core::model::{
    Assertion, AssertionOperator, AssertionTarget, Auth, Request, SecretRef, TypedValue,
};
use apiclient_core::variable::ScopeStack;
use apiclient_ui::runner::{Engines, SendJob};
use serde_json::Value;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn text(value: &str) -> TypedValue {
    TypedValue::Value(Value::String(value.to_string()))
}

fn assertion(
    target: AssertionTarget,
    path: Option<&str>,
    operator: AssertionOperator,
    expected: TypedValue,
) -> Assertion {
    Assertion {
        id: uuid::Uuid::new_v4(),
        target,
        path: path.map(str::to_string),
        operator,
        expected,
        enabled: true,
    }
}

fn body_assertion(path: &str, operator: AssertionOperator, expected: TypedValue) -> Assertion {
    assertion(AssertionTarget::Body, Some(path), operator, expected)
}

fn request_with(method: &str, url: String) -> Request {
    let mut request = Request::new("集成测试请求");
    request.method = method.to_string();
    request.url = url;
    request
}

/// Runs one request on a blocking thread, exactly as the GUI worker does.
async fn run(request: Request) -> RunSummary {
    run_with_secrets(request, None).await
}

/// Same as [`run`], with a credential resolver that answers `s3cret` for
/// `reference`.
async fn run_with_secrets(request: Request, secret_reference: Option<&'static str>) -> RunSummary {
    tokio::task::spawn_blocking(move || {
        let engines = Engines::with_defaults().expect("engines");
        let job = SendJob {
            request,
            collection_script: None,
            // No tree in hand: these tests exercise the request itself.
            collection: None,
            folders: Vec::new(),
            scopes: ScopeStack::new(),
            cancel: CancellationToken::new(),
        };
        let resolver = move |reference: &SecretRef| {
            (secret_reference == Some(reference.as_str())).then(|| "s3cret".to_string())
        };
        let (summary, _scopes) = apiclient_ui::runner::execute_with_state(&engines, job, &resolver);
        summary
    })
    .await
    .expect("the send worker must not panic")
}

// ---------------------------------------------------------------------------
// Declarative assertions against bytes that really arrived
// ---------------------------------------------------------------------------

#[tokio::test]
async fn status_assertion_passes_against_a_live_response() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users"))
        .respond_with(ResponseTemplate::new(200).set_body_string("[]"))
        .mount(&server)
        .await;

    let mut request = request_with("GET", format!("{}/users", server.uri()));
    request.assertions = vec![assertion(
        AssertionTarget::Status,
        None,
        AssertionOperator::Eq,
        TypedValue::from_json(200),
    )];

    let summary = run(request).await;
    assert_eq!(summary.http.as_ref().map(|r| r.status), Some(200));
    assert_eq!(summary.declarative_results.len(), 1);
    assert!(summary.declarative_results[0].passed);
    assert!(summary.passed());
}

#[tokio::test]
async fn header_name_is_matched_case_insensitively_through_the_http_engine() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/trace"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("X-Request-Id", "abc-123")
                .set_body_raw(r#"{"ok":true}"#, "application/json"),
        )
        .mount(&server)
        .await;

    let mut request = request_with("GET", format!("{}/trace", server.uri()));
    // The GUI stores what the user typed; the user does not know the server's
    // casing, so the lookup must not depend on it.
    request.assertions = vec![
        assertion(
            AssertionTarget::Header,
            Some("x-request-id"),
            AssertionOperator::Eq,
            text("abc-123"),
        ),
        assertion(
            AssertionTarget::Header,
            Some("Content-Type"),
            AssertionOperator::Contains,
            text("json"),
        ),
    ];

    let summary = run(request).await;
    assert_eq!(summary.declarative_results.len(), 2);
    assert!(
        summary.declarative_results.iter().all(|r| r.passed),
        "results: {:#?}",
        summary.declarative_results
    );
}

#[tokio::test]
async fn json_body_path_resolves_against_the_received_body() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/people"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"users":[{"email":"ada@example.com","age":36}],"tags":["a","b"]}"#,
        ))
        .mount(&server)
        .await;

    let mut request = request_with("GET", format!("{}/people", server.uri()));
    request.assertions = vec![
        body_assertion(
            "users[0].email",
            AssertionOperator::Eq,
            text("ada@example.com"),
        ),
        body_assertion(
            "users[0].age",
            AssertionOperator::Gte,
            TypedValue::from_json(18),
        ),
        body_assertion(
            "tags.length",
            AssertionOperator::Eq,
            TypedValue::from_json(2),
        ),
    ];

    let summary = run(request).await;
    assert!(
        summary.declarative_results.iter().all(|r| r.passed),
        "results: {:#?}",
        summary.declarative_results
    );
}

#[tokio::test]
async fn a_failing_assertion_names_the_expected_and_the_actual_value() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users/7"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .mount(&server)
        .await;

    let mut request = request_with("GET", format!("{}/users/7", server.uri()));
    request.assertions = vec![assertion(
        AssertionTarget::Status,
        None,
        AssertionOperator::Eq,
        TypedValue::from_json(201),
    )];

    let summary = run(request).await;
    let result = &summary.declarative_results[0];
    assert!(!result.passed);
    let error = result.error.as_deref().unwrap_or_default();
    assert!(error.contains("201"), "expected 201 in: {error}");
    assert!(error.contains("200"), "actual 200 in: {error}");
    assert!(!summary.passed(), "a failing assertion must fail the run");
}

#[tokio::test]
async fn response_time_assertion_uses_the_measured_duration() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/slow-ish"))
        .respond_with(ResponseTemplate::new(200).set_delay(std::time::Duration::from_millis(120)))
        .mount(&server)
        .await;

    let mut request = request_with("GET", format!("{}/slow-ish", server.uri()));
    request.assertions = vec![
        assertion(
            AssertionTarget::ResponseTime,
            None,
            AssertionOperator::Gte,
            TypedValue::from_json(100),
        ),
        assertion(
            AssertionTarget::ResponseTime,
            None,
            AssertionOperator::Lte,
            TypedValue::from_json(60_000),
        ),
    ];

    let summary = run(request).await;
    let elapsed = summary.http.as_ref().map(|r| r.elapsed_ms).unwrap_or(0);
    assert!(
        elapsed >= 100,
        "measured {elapsed}ms, mock server slept 120ms"
    );
    assert!(
        summary.declarative_results.iter().all(|r| r.passed),
        "results: {:#?}",
        summary.declarative_results
    );
}

#[tokio::test]
async fn a_disabled_assertion_is_not_evaluated() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/any"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;

    let mut request = request_with("GET", format!("{}/any", server.uri()));
    let mut disabled = assertion(
        AssertionTarget::Status,
        None,
        AssertionOperator::Eq,
        TypedValue::from_json(500),
    );
    disabled.enabled = false;
    request.assertions = vec![disabled];

    let summary = run(request).await;
    assert!(summary.declarative_results.is_empty());
    assert!(summary.passed());
}

#[tokio::test]
async fn a_regex_assertion_matches_the_body() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"token":"ab12cd"}"#))
        .mount(&server)
        .await;

    let mut request = request_with("GET", format!("{}/token", server.uri()));
    request.assertions = vec![body_assertion(
        "token",
        AssertionOperator::Matches,
        text("^[a-z0-9]{6}$"),
    )];

    let summary = run(request).await;
    assert!(summary.declarative_results[0].passed);
}

#[tokio::test]
async fn a_non_two_hundred_response_is_a_normal_run_not_a_transport_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/boom"))
        .respond_with(ResponseTemplate::new(503).set_body_string(r#"{"error":"down"}"#))
        .mount(&server)
        .await;

    let mut request = request_with("GET", format!("{}/boom", server.uri()));
    request.assertions = vec![
        assertion(
            AssertionTarget::Status,
            None,
            AssertionOperator::Gte,
            TypedValue::from_json(500),
        ),
        body_assertion("error", AssertionOperator::Exists, TypedValue::Undefined),
    ];

    let summary = run(request).await;
    assert_eq!(summary.http.as_ref().map(|r| r.status), Some(503));
    assert!(summary.script_error.is_none(), "5xx is not a script error");
    assert!(
        summary.declarative_results.iter().all(|r| r.passed),
        "results: {:#?}",
        summary.declarative_results
    );
}

// ---------------------------------------------------------------------------
// The two tracks in one summary
// ---------------------------------------------------------------------------

#[tokio::test]
async fn script_and_declarative_tracks_merge_into_one_summary() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/items"))
        .respond_with(ResponseTemplate::new(201).set_body_string(r#"{"id":7}"#))
        .mount(&server)
        .await;

    let mut request = request_with("POST", format!("{}/items", server.uri()));
    request.post_response_script = Some(
        r#"console.log("script ran");
pm.test("返回 id", function () {
    pm.expect(pm.response.json().id).to.equal(7);
});"#
            .to_string(),
    );
    request.assertions = vec![assertion(
        AssertionTarget::Status,
        None,
        AssertionOperator::Eq,
        TypedValue::from_json(201),
    )];

    let summary = run(request).await;
    assert_eq!(summary.script_results.len(), 1, "one pm.test assertion");
    assert_eq!(
        summary.declarative_results.len(),
        1,
        "one declarative assertion"
    );
    assert_eq!(summary.counts(), (2, 0));
    // Script results lead, declarative follow — the documented display order.
    let all = summary.all_results();
    assert_eq!(all[0].name, "返回 id");
    assert_eq!(
        all[1].source,
        apiclient_core::model::TestSource::Declarative
    );
    assert!(
        summary
            .console
            .iter()
            .any(|line| line.contains("script ran"))
    );
    assert!(summary.passed());
}

#[tokio::test]
async fn a_throwing_post_response_script_fails_the_run_even_when_assertions_pass() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ok"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;

    let mut request = request_with("GET", format!("{}/ok", server.uri()));
    request.post_response_script = Some(r#"throw new Error("boom");"#.to_string());
    request.assertions = vec![assertion(
        AssertionTarget::Status,
        None,
        AssertionOperator::Eq,
        TypedValue::from_json(200),
    )];

    let summary = run(request).await;
    assert!(summary.http.is_some(), "the exchange itself succeeded");
    let error = summary.script_error.as_deref().unwrap_or_default();
    assert!(error.contains("boom"), "script error was: {error}");
    assert!(summary.declarative_results.iter().all(|r| r.passed));
    assert!(
        !summary.passed(),
        "a script error must fail the run even with passing assertions"
    );
}

#[tokio::test]
async fn a_failing_pre_request_script_stops_the_run_before_the_wire() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut request = request_with("GET", format!("{}/never", server.uri()));
    request.pre_request_script = Some(r#"throw new Error("stop");"#.to_string());
    request.assertions = vec![assertion(
        AssertionTarget::Status,
        None,
        AssertionOperator::Eq,
        TypedValue::from_json(200),
    )];

    let summary = run(request).await;
    let received = server.received_requests().await.unwrap_or_default();
    assert!(
        received.is_empty(),
        "a throwing pre-request script must not send: {:?}",
        received.iter().map(|r| r.url.path()).collect::<Vec<_>>()
    );
    assert!(summary.http.is_none());
    assert!(summary.script_error.is_some());
    assert!(
        summary.declarative_results.is_empty(),
        "nothing to assert without a response"
    );
    assert!(!summary.passed());
}

// ---------------------------------------------------------------------------
// Secrets travel through the same run
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_resolved_bearer_secret_becomes_an_authorization_header() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/private"))
        .and(header("authorization", "Bearer s3cret"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;

    let mut request = request_with("GET", format!("{}/private", server.uri()));
    request.auth = Some(Auth::Bearer {
        token: SecretRef::new("prod-token"),
    });

    let summary = run_with_secrets(request, Some("prod-token")).await;
    assert_eq!(summary.http.as_ref().map(|r| r.status), Some(200));
    assert!(summary.passed());
}
