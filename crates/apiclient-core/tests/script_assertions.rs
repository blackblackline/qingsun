//! Task 8 + Task 9 acceptance tests: `pm.request` / `pm.response` snapshots and
//! the `pm.expect` / `pm.test` assertion surface.
//!
//! Each test runs a short script through the real engine, so the JS prelude,
//! the QuickJS sandbox and the Rust envelope are exercised end to end.

use std::time::Duration;

use apiclient_core::model::{ScriptPhase, TestSource};
use apiclient_core::script::{
    CancellationToken, ScopeSnapshot, ScriptEngine, ScriptInput, ScriptOutput,
};
use serde_json::json;

fn quick_engine() -> ScriptEngine {
    ScriptEngine::with_limits(8 * 1024 * 1024, 1024 * 1024, Duration::from_millis(500))
}

async fn run_with(source: &str, input: ScriptInput) -> ScriptOutput {
    quick_engine()
        .execute(source, input, CancellationToken::new())
        .await
        .expect("script must run")
}

/// A pre-request input carrying the request snapshot the UI would build.
fn pre_request_input(request: serde_json::Value) -> ScriptInput {
    let mut input = ScriptInput::new(ScriptPhase::PreRequest, ScopeSnapshot::new());
    input.request = request;
    input
}

/// A post-response input carrying the request and response snapshots.
fn post_response_input(request: serde_json::Value, response: serde_json::Value) -> ScriptInput {
    let mut input = ScriptInput::new(ScriptPhase::PostResponse, ScopeSnapshot::new());
    input.request = request;
    input.response = Some(response);
    input
}

// ---------------------------------------------------------------------------
// Task 8: pm.request / pm.response
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pm_request_exposes_method_url_and_headers() {
    let output = run_with(
        r#"
        pm.test("method is visible", function () {
            pm.expect(pm.request.method).to.equal("GET");
        });
        pm.test("url is visible", function () {
            pm.expect(pm.request.url).to.equal("https://api.test/items");
        });
        pm.test("header lookup is case-insensitive", function () {
            pm.expect(pm.request.get("CONTENT-TYPE")).to.equal("application/json");
        });
        pm.test("missing header is undefined", function () {
            pm.expect(pm.request.get("x-nope")).to.be.undefined();
        });
    "#,
        pre_request_input(json!({
            "method": "GET",
            "url": "https://api.test/items",
            "headers": [{"key": "Content-Type", "value": "application/json"}],
        })),
    )
    .await;
    assert!(
        output.tests.iter().all(|test| test.passed),
        "all four must pass: {:?}",
        output.tests
    );
    assert_eq!(output.tests.len(), 4);
}

#[tokio::test]
async fn pm_response_exposes_status_body_and_helpers() {
    let output = run_with(
        r#"
        pm.test("code and status text", function () {
            pm.expect(pm.response.code).to.equal(200);
            pm.expect(pm.response.status).to.equal("OK");
        });
        pm.test("json() parses the body", function () {
            pm.expect(pm.response.json().name).to.equal("Ada");
        });
        pm.test("header lookup ignores case", function () {
            pm.expect(pm.response.get("CONTENT-TYPE")).to.equal("application/json");
        });
        pm.test("response time is a number", function () {
            pm.expect(pm.response.responseTime).to.be.a("number");
        });
    "#,
        post_response_input(
            json!({"method": "GET", "url": "https://api.test/items", "headers": []}),
            json!({
                "status": 200,
                "statusText": "OK",
                "headers": [{"key": "Content-Type", "value": "application/json"}],
                "bodyText": "{\"name\": \"Ada\"}",
                "elapsedMs": 42,
                "sizeBytes": 15,
                "truncated": false,
            }),
        ),
    )
    .await;
    assert!(
        output.tests.iter().all(|test| test.passed),
        "all four must pass: {:?}",
        output.tests
    );
}

#[tokio::test]
async fn pm_response_is_undefined_in_pre_request_phase() {
    let output = run_with(
        r#"
        pm.test("no response yet", function () {
            pm.expect(pm.response).to.be.undefined();
        });
    "#,
        pre_request_input(json!({"method": "GET", "url": "https://api.test"})),
    )
    .await;
    assert!(output.tests[0].passed, "{:?}", output.tests[0]);
}

// ---------------------------------------------------------------------------
// Task 9: pm.expect — operators, negation, and the failure contract
// ---------------------------------------------------------------------------

#[tokio::test]
async fn expect_passes_through_the_language_chain() {
    let output = run_with(
        r#"
        pm.test("chain sugar", function () {
            pm.expect(1).to.be.at.least(0);
            pm.expect("abc").that.is.a("string");
        });
    "#,
        pre_request_input(json!({})),
    )
    .await;
    assert!(output.tests[0].passed, "{:?}", output.tests[0]);
}

#[tokio::test]
async fn expect_numeric_comparisons() {
    let output = run_with(
        r#"
        pm.test("numbers", function () {
            pm.expect(5).to.be.above(4);
            pm.expect(5).to.be.below(6);
            pm.expect(5).to.be.within(1, 10);
            pm.expect(5).to.not.be.above(5);
        });
    "#,
        pre_request_input(json!({})),
    )
    .await;
    assert!(output.tests[0].passed, "{:?}", output.tests[0]);
}

#[tokio::test]
async fn expect_eql_is_deep_and_type_preserving() {
    let output = run_with(
        r#"
        pm.test("deep equality", function () {
            pm.expect({a: [1, {b: 2}]}).to.eql({a: [1, {b: 2}]});
        });
        pm.test("eql distinguishes 1 from '1'", function () {
            pm.expect(1).to.not.eql("1");
        });
    "#,
        pre_request_input(json!({})),
    )
    .await;
    assert!(output.tests.iter().all(|test| test.passed));
}

#[tokio::test]
async fn expect_contain_property_and_length() {
    let output = run_with(
        r#"
        pm.test("collections", function () {
            pm.expect("hello world").to.contain("world");
            pm.expect([1, 2, 3]).to.contain(2);
            pm.expect({a: 1}).to.have.property("a");
            pm.expect({a: 1}).to.have.property("a", 1);
            pm.expect([1, 2]).to.have.lengthOf(2);
        });
    "#,
        pre_request_input(json!({})),
    )
    .await;
    assert!(output.tests[0].passed, "{:?}", output.tests[0]);
}

#[tokio::test]
async fn expect_match_and_exist_and_ok() {
    let output = run_with(
        r#"
        pm.test("misc", function () {
            pm.expect("v1.2").to.match(/^v\d/);
            pm.expect(null).to.not.exist();
            pm.expect(1).to.be.ok();
            pm.expect("x").to.be.oneOf(["x", "y"]);
        });
    "#,
        pre_request_input(json!({})),
    )
    .await;
    assert!(output.tests[0].passed, "{:?}", output.tests[0]);
}

#[tokio::test]
async fn a_failing_expect_marks_the_test_failed_with_the_message() {
    let output = run_with(
        r#"
        pm.test("deliberate failure", function () {
            pm.expect(1).to.equal(2);
        });
        pm.test("still runs", function () {
            pm.expect(true).to.be.ok();
        });
    "#,
        pre_request_input(json!({})),
    )
    .await;
    assert_eq!(output.tests.len(), 2, "both tests must be recorded");
    assert!(!output.tests[0].passed);
    let error = output.tests[0].error.as_deref().unwrap_or("");
    assert!(
        error.contains("2") && error.contains("1"),
        "failure must carry actual and expected: {error}"
    );
    assert!(output.tests[1].passed, "a failure must not stop the script");
}

#[tokio::test]
async fn test_results_carry_the_post_response_phase_and_source() {
    let output = run_with(
        r#"
        pm.test("tagged", function () {});
    "#,
        post_response_input(json!({}), json!({"status": 200, "statusText": "OK"})),
    )
    .await;
    assert_eq!(output.tests.len(), 1);
    assert_eq!(output.tests[0].phase, ScriptPhase::PostResponse);
    assert_eq!(output.tests[0].source, TestSource::Script);
    assert!(output.tests[0].passed);
}

#[tokio::test]
async fn a_throwing_test_records_the_error_not_a_script_failure() {
    let output = run_with(
        r#"
        pm.test("throws", function () {
            throw new Error("boom");
        });
    "#,
        pre_request_input(json!({})),
    )
    .await;
    assert_eq!(output.tests.len(), 1);
    assert!(!output.tests[0].passed);
    assert_eq!(output.tests[0].error.as_deref(), Some("boom"));
}

#[tokio::test]
async fn response_time_and_size_feeds_realistic_assertions() {
    let output = run_with(
        r#"
        pm.test("latency budget", function () {
            pm.expect(pm.response.responseTime).to.be.below(500);
            pm.expect(pm.response.code).to.be.within(200, 299);
        });
    "#,
        post_response_input(
            json!({}),
            json!({"status": 204, "statusText": "No Content", "elapsedMs": 120, "sizeBytes": 0}),
        ),
    )
    .await;
    assert!(output.tests[0].passed, "{:?}", output.tests[0]);
}
