//! Task 11 conformance tests for the declarative assertion engine.
//!
//! Nothing here starts a script runtime: the engine is pure Rust over a
//! [`Response`] value, so every case is a plain function call.

use apiclient_core::assertion::{RunSummary, evaluate, evaluate_one, resolve_body_path};
use apiclient_core::model::{
    Assertion, AssertionOperator, AssertionTarget, KeyValue, Response, ScriptPhase, TestResult,
    TestSource, TypedValue,
};
use serde_json::{Value, json};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn header(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.to_string(),
        value: value.to_string(),
        enabled: true,
        secret: false,
    }
}

fn sample_response() -> Response {
    Response {
        status: 200,
        status_text: "OK".to_string(),
        headers: vec![
            header("Content-Type", "application/json; charset=utf-8"),
            header("X-Request-Id", "abc-123"),
        ],
        body: br#"{"users":[{"email":"ada@example.com","age":36}],"meta":{"total":1},"tags":["a","b"]}"#.to_vec(),
        body_text: r#"{"users":[{"email":"ada@example.com","age":36}],"meta":{"total":1},"tags":["a","b"]}"#
            .to_string(),
        cookies: Vec::new(),
        truncated: false,
        elapsed_ms: 142,
        size_bytes: 88,
    }
}

fn assertion(
    target: AssertionTarget,
    path: Option<&str>,
    operator: AssertionOperator,
    expected: TypedValue,
) -> Assertion {
    Assertion {
        id: Uuid::new_v4(),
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

fn text(value: &str) -> TypedValue {
    TypedValue::Value(Value::String(value.to_string()))
}

// ---------------------------------------------------------------------------
// 1. resolve_body_path
// ---------------------------------------------------------------------------

#[test]
fn resolves_bracket_index() {
    let body = sample_response();
    let parsed: Value = serde_json::from_str(&body.body_text).unwrap();
    assert_eq!(
        resolve_body_path(&parsed, "users[0].email"),
        Some(json!("ada@example.com"))
    );
}

#[test]
fn resolves_dot_index() {
    let parsed: Value = serde_json::from_str(&sample_response().body_text).unwrap();
    assert_eq!(
        resolve_body_path(&parsed, "users.0.email"),
        Some(json!("ada@example.com"))
    );
}

#[test]
fn resolves_nested_object_segment() {
    let parsed: Value = serde_json::from_str(&sample_response().body_text).unwrap();
    assert_eq!(resolve_body_path(&parsed, "meta.total"), Some(json!(1)));
}

#[test]
fn resolves_array_length() {
    let parsed: Value = serde_json::from_str(&sample_response().body_text).unwrap();
    assert_eq!(resolve_body_path(&parsed, "tags.length"), Some(json!(2)));
}

#[test]
fn resolves_missing_path_to_none() {
    let parsed: Value = serde_json::from_str(&sample_response().body_text).unwrap();
    assert_eq!(resolve_body_path(&parsed, "users[9].email"), None);
    assert_eq!(resolve_body_path(&parsed, "meta.missing"), None);
    assert_eq!(resolve_body_path(&parsed, "nope.deep.path"), None);
}

#[test]
fn resolves_root_for_empty_and_dot_path() {
    let parsed = json!({ "a": 1 });
    assert_eq!(resolve_body_path(&parsed, ""), Some(json!({ "a": 1 })));
    assert_eq!(resolve_body_path(&parsed, "."), Some(json!({ "a": 1 })));
}

#[test]
fn resolves_string_length_by_characters() {
    let parsed = json!({ "name": "ada" });
    assert_eq!(resolve_body_path(&parsed, "name.length"), Some(json!(3)));
}

// ---------------------------------------------------------------------------
// 2. Status
// ---------------------------------------------------------------------------

#[test]
fn status_eq_matching_code_passes() {
    let response = sample_response();
    let assertion = assertion(
        AssertionTarget::Status,
        None,
        AssertionOperator::Eq,
        TypedValue::Value(json!(200)),
    );
    let result = evaluate_one(&assertion, &response);
    assert!(result.passed, "expected pass, got {:?}", result.error);
    assert!(result.error.is_none());
    assert_eq!(result.phase, ScriptPhase::PostResponse);
    assert_eq!(result.source, TestSource::Declarative);
    assert_eq!(result.name, "Status Eq 200");
}

#[test]
fn status_eq_wrong_code_fails_with_both_values_in_message() {
    let response = sample_response();
    let assertion = assertion(
        AssertionTarget::Status,
        None,
        AssertionOperator::Eq,
        TypedValue::Value(json!(404)),
    );
    let result = evaluate_one(&assertion, &response);
    assert!(!result.passed);
    let error = result.error.expect("failure must carry a message");
    assert!(
        error.contains("200"),
        "message should mention actual 200: {error}"
    );
    assert!(
        error.contains("404"),
        "message should mention expected 404: {error}"
    );
    assert_eq!(result.actual, Some(TypedValue::Value(json!(200))));
    assert_eq!(result.expected, Some(TypedValue::Value(json!(404))));
}

// ---------------------------------------------------------------------------
// 3. Headers (case-insensitive)
// ---------------------------------------------------------------------------

#[test]
fn header_lookup_is_case_insensitive() {
    let response = sample_response();
    let canonical = assertion(
        AssertionTarget::Header,
        Some("Content-Type"),
        AssertionOperator::Contains,
        text("application/json"),
    );
    let lowercase = assertion(
        AssertionTarget::Header,
        Some("content-type"),
        AssertionOperator::Contains,
        text("application/json"),
    );
    let uppercase = assertion(
        AssertionTarget::Header,
        Some("CONTENT-TYPE"),
        AssertionOperator::Eq,
        text("application/json; charset=utf-8"),
    );

    assert!(evaluate_one(&canonical, &response).passed);
    assert!(evaluate_one(&lowercase, &response).passed);
    assert!(evaluate_one(&uppercase, &response).passed);
}

#[test]
fn missing_header_fails_exists() {
    let response = sample_response();
    let assertion = assertion(
        AssertionTarget::Header,
        Some("X-Missing"),
        AssertionOperator::Exists,
        TypedValue::Undefined,
    );
    let result = evaluate_one(&assertion, &response);
    assert!(!result.passed);
    assert_eq!(result.actual, Some(TypedValue::Undefined));
}

#[test]
fn present_header_passes_exists() {
    let response = sample_response();
    let assertion = assertion(
        AssertionTarget::Header,
        Some("x-request-id"),
        AssertionOperator::Exists,
        TypedValue::Undefined,
    );
    assert!(evaluate_one(&assertion, &response).passed);
}

// ---------------------------------------------------------------------------
// 4. Body paths
// ---------------------------------------------------------------------------

#[test]
fn body_path_contains_at_sign() {
    let response = sample_response();
    let assertion = body_assertion("users[0].email", AssertionOperator::Contains, text("@"));
    let result = evaluate_one(&assertion, &response);
    assert!(result.passed, "expected pass, got {:?}", result.error);
    assert_eq!(result.name, r#"body users[0].email Contains "@""#);
}

#[test]
fn body_path_missing_fails_eq() {
    let response = sample_response();
    let assertion = body_assertion("users[0].phone", AssertionOperator::Eq, text("1"));
    let result = evaluate_one(&assertion, &response);
    assert!(!result.passed);
    assert_eq!(result.actual, Some(TypedValue::Undefined));
}

#[test]
fn body_that_is_not_json_is_treated_as_one_string() {
    let mut response = sample_response();
    response.body_text = "plain text body".to_string();
    let assertion = body_assertion("", AssertionOperator::Contains, text("plain"));
    assert!(evaluate_one(&assertion, &response).passed);
}

// ---------------------------------------------------------------------------
// 5. Deep equality
// ---------------------------------------------------------------------------

#[test]
fn deep_eq_objects_ignore_key_order() {
    let mut response = sample_response();
    response.body_text = r#"{"a":1,"b":2}"#.to_string();
    let assertion = body_assertion(
        "",
        AssertionOperator::Eq,
        TypedValue::Value(json!({ "b": 2, "a": 1 })),
    );
    let result = evaluate_one(&assertion, &response);
    assert!(
        result.passed,
        "key order must not matter, got {:?}",
        result.error
    );
}

#[test]
fn deep_eq_objects_with_different_keys_are_not_equal() {
    let mut response = sample_response();
    response.body_text = r#"{"a":1,"b":2}"#.to_string();
    let assertion = body_assertion(
        "",
        AssertionOperator::Eq,
        TypedValue::Value(json!({ "a": 1, "c": 2 })),
    );
    assert!(!evaluate_one(&assertion, &response).passed);
}

#[test]
fn deep_eq_arrays_are_order_sensitive() {
    let mut response = sample_response();
    response.body_text = "[1,2]".to_string();
    let assertion = body_assertion("", AssertionOperator::Eq, TypedValue::Value(json!([2, 1])));
    assert!(
        !evaluate_one(&assertion, &response).passed,
        "array order must matter"
    );

    let assertion = body_assertion("", AssertionOperator::Eq, TypedValue::Value(json!([1, 2])));
    assert!(evaluate_one(&assertion, &response).passed);
}

#[test]
fn deep_eq_compares_nested_structures() {
    let mut response = sample_response();
    response.body_text = r#"{"outer":{"x":[1,{"y":true}]}}"#.to_string();
    let assertion = body_assertion(
        "",
        AssertionOperator::Eq,
        TypedValue::Value(json!({ "outer": { "x": [1, { "y": true }] } })),
    );
    assert!(evaluate_one(&assertion, &response).passed);

    let assertion = body_assertion(
        "",
        AssertionOperator::Eq,
        TypedValue::Value(json!({ "outer": { "x": [1, { "y": false }] } })),
    );
    assert!(!evaluate_one(&assertion, &response).passed);
}

#[test]
fn neq_is_the_negation_of_deep_eq() {
    let response = sample_response();
    let assertion = body_assertion(
        "meta.total",
        AssertionOperator::Neq,
        TypedValue::Value(json!(2)),
    );
    assert!(evaluate_one(&assertion, &response).passed);

    let assertion = body_assertion(
        "meta.total",
        AssertionOperator::Neq,
        TypedValue::Value(json!(1)),
    );
    assert!(!evaluate_one(&assertion, &response).passed);
}

// ---------------------------------------------------------------------------
// 6. Numeric comparison
// ---------------------------------------------------------------------------

#[test]
fn numeric_ordering_operators() {
    let response = sample_response();
    let gte = body_assertion(
        "meta.total",
        AssertionOperator::Gte,
        TypedValue::Value(json!(1)),
    );
    assert!(evaluate_one(&gte, &response).passed);

    let lt = body_assertion(
        "meta.total",
        AssertionOperator::Lt,
        TypedValue::Value(json!(1)),
    );
    assert!(!evaluate_one(&lt, &response).passed);

    let gt = body_assertion(
        "meta.total",
        AssertionOperator::Gt,
        TypedValue::Value(json!(1)),
    );
    assert!(!evaluate_one(&gt, &response).passed);

    let lte = body_assertion(
        "meta.total",
        AssertionOperator::Lte,
        TypedValue::Value(json!(1)),
    );
    assert!(evaluate_one(&lte, &response).passed);
}

#[test]
fn ordering_operator_fails_on_non_numeric_actual() {
    let response = sample_response();
    let assertion = body_assertion(
        "users[0].email",
        AssertionOperator::Gt,
        TypedValue::Value(json!(0)),
    );
    let result = evaluate_one(&assertion, &response);
    assert!(!result.passed);
    assert!(result.error.is_some());
}

#[test]
fn response_time_uses_elapsed_ms() {
    let response = sample_response();
    let assertion = assertion(
        AssertionTarget::ResponseTime,
        None,
        AssertionOperator::Lt,
        TypedValue::Value(json!(500)),
    );
    let result = evaluate_one(&assertion, &response);
    assert!(result.passed);
    assert_eq!(result.actual, Some(TypedValue::Value(json!(142))));
    assert_eq!(result.name, "ResponseTime Lt 500");
}

// ---------------------------------------------------------------------------
// 7. Remaining operators
// ---------------------------------------------------------------------------

#[test]
fn in_and_not_in() {
    let response = sample_response();
    let in_assertion = assertion(
        AssertionTarget::Status,
        None,
        AssertionOperator::In,
        TypedValue::Value(json!([200, 201, 204])),
    );
    assert!(evaluate_one(&in_assertion, &response).passed);

    let in_fail = assertion(
        AssertionTarget::Status,
        None,
        AssertionOperator::In,
        TypedValue::Value(json!([400, 404])),
    );
    assert!(!evaluate_one(&in_fail, &response).passed);

    let not_in = assertion(
        AssertionTarget::Status,
        None,
        AssertionOperator::NotIn,
        TypedValue::Value(json!([400, 404])),
    );
    assert!(evaluate_one(&not_in, &response).passed);

    let not_in_fail = assertion(
        AssertionTarget::Status,
        None,
        AssertionOperator::NotIn,
        TypedValue::Value(json!([200, 404])),
    );
    assert!(!evaluate_one(&not_in_fail, &response).passed);
}

#[test]
fn contains_on_a_string() {
    let response = sample_response();
    let hit = body_assertion(
        "users[0].email",
        AssertionOperator::Contains,
        text("example.com"),
    );
    assert!(evaluate_one(&hit, &response).passed);

    let miss = body_assertion(
        "users[0].email",
        AssertionOperator::Contains,
        text("nowhere.test"),
    );
    assert!(!evaluate_one(&miss, &response).passed);

    let negated = body_assertion(
        "users[0].email",
        AssertionOperator::NotContains,
        text("nowhere.test"),
    );
    assert!(evaluate_one(&negated, &response).passed);
}

#[test]
fn contains_on_an_array() {
    let response = sample_response();
    let hit = body_assertion("tags", AssertionOperator::Contains, text("b"));
    assert!(evaluate_one(&hit, &response).passed);

    let miss = body_assertion("tags", AssertionOperator::Contains, text("z"));
    assert!(!evaluate_one(&miss, &response).passed);

    let negated = body_assertion("tags", AssertionOperator::NotContains, text("z"));
    assert!(evaluate_one(&negated, &response).passed);
}

#[test]
fn matches_with_regex() {
    let response = sample_response();
    let hit = body_assertion(
        "users[0].email",
        AssertionOperator::Matches,
        text(r"^[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,}$"),
    );
    assert!(evaluate_one(&hit, &response).passed);

    let miss = body_assertion("users[0].email", AssertionOperator::Matches, text(r"^\d+$"));
    assert!(!evaluate_one(&miss, &response).passed);
}

#[test]
fn matches_accepts_a_slash_delimited_pattern_with_flags() {
    let response = sample_response();
    let assertion = body_assertion(
        "users[0].email",
        AssertionOperator::Matches,
        text(r"/^ADA@EXAMPLE\.COM$/i"),
    );
    assert!(evaluate_one(&assertion, &response).passed);
}

#[test]
fn type_operator() {
    let response = sample_response();
    let cases = [
        ("users", "array", true),
        ("users[0].email", "string", true),
        ("meta.total", "number", true),
        ("users[0].email", "number", false),
    ];
    for (path, wanted, expected_pass) in cases {
        let assertion = body_assertion(path, AssertionOperator::Type, text(wanted));
        let result = evaluate_one(&assertion, &response);
        assert_eq!(result.passed, expected_pass, "path {path} as {wanted}");
    }

    let missing = body_assertion("nope", AssertionOperator::Type, text("undefined"));
    assert!(evaluate_one(&missing, &response).passed);
}

#[test]
fn length_operator() {
    let response = sample_response();
    let array_len = body_assertion(
        "tags",
        AssertionOperator::Length,
        TypedValue::Value(json!(2)),
    );
    assert!(evaluate_one(&array_len, &response).passed);

    let string_len = body_assertion(
        "users[0].email",
        AssertionOperator::Length,
        TypedValue::Value(json!(15)),
    );
    assert!(evaluate_one(&string_len, &response).passed);

    let object_len = body_assertion(
        "meta",
        AssertionOperator::Length,
        TypedValue::Value(json!(1)),
    );
    assert!(evaluate_one(&object_len, &response).passed);

    let wrong = body_assertion(
        "tags",
        AssertionOperator::Length,
        TypedValue::Value(json!(3)),
    );
    assert!(!evaluate_one(&wrong, &response).passed);
}

#[test]
fn exists_on_a_present_body_path() {
    let response = sample_response();
    let assertion = body_assertion(
        "meta.total",
        AssertionOperator::Exists,
        TypedValue::Undefined,
    );
    assert!(evaluate_one(&assertion, &response).passed);
}

// ---------------------------------------------------------------------------
// 8. Disabled assertions are skipped
// ---------------------------------------------------------------------------

#[test]
fn evaluate_skips_disabled_assertions() {
    let response = sample_response();
    let mut disabled = assertion(
        AssertionTarget::Status,
        None,
        AssertionOperator::Eq,
        TypedValue::Value(json!(500)),
    );
    disabled.enabled = false;

    let enabled = assertion(
        AssertionTarget::Status,
        None,
        AssertionOperator::Eq,
        TypedValue::Value(json!(200)),
    );

    let results = evaluate(&[disabled, enabled], &response);
    assert_eq!(results.len(), 1, "the disabled assertion must be skipped");
    assert!(results[0].passed);
}

#[test]
fn evaluate_returns_results_in_order() {
    let response = sample_response();
    let assertions = vec![
        assertion(
            AssertionTarget::Status,
            None,
            AssertionOperator::Eq,
            TypedValue::Value(json!(200)),
        ),
        body_assertion(
            "meta.total",
            AssertionOperator::Gte,
            TypedValue::Value(json!(1)),
        ),
        body_assertion("users[0].email", AssertionOperator::Contains, text("@")),
    ];
    let results = evaluate(&assertions, &response);
    assert_eq!(results.len(), 3);
    assert!(results.iter().all(|result| result.passed));
    assert!(results.iter().all(|r| r.source == TestSource::Declarative));
    assert!(results.iter().all(|r| r.phase == ScriptPhase::PostResponse));
}

// ---------------------------------------------------------------------------
// 9. RunSummary::passed
// ---------------------------------------------------------------------------

fn passing_script_result() -> TestResult {
    TestResult::passed("script ok", ScriptPhase::PostResponse, TestSource::Script)
}

fn failing_result() -> TestResult {
    TestResult::failed(
        "script bad",
        ScriptPhase::PostResponse,
        TestSource::Script,
        "boom",
    )
}

fn summary_with(http: Option<Response>) -> RunSummary {
    RunSummary {
        http,
        script_error: None,
        script_results: vec![passing_script_result()],
        declarative_results: vec![TestResult::passed(
            "Status Eq 200",
            ScriptPhase::PostResponse,
            TestSource::Declarative,
        )],
        console: vec!["hello".to_string()],
    }
}

#[test]
fn run_summary_passes_when_everything_passes() {
    assert!(summary_with(Some(sample_response())).passed());
}

#[test]
fn run_summary_fails_without_a_response() {
    assert!(!summary_with(None).passed());
}

#[test]
fn run_summary_fails_on_script_error() {
    let mut summary = summary_with(Some(sample_response()));
    summary.script_error = Some("TypeError: undefined is not a function".to_string());
    assert!(!summary.passed());
}

#[test]
fn run_summary_fails_on_a_failing_script_assertion() {
    let mut summary = summary_with(Some(sample_response()));
    summary.script_results.push(failing_result());
    assert!(!summary.passed());
}

#[test]
fn run_summary_fails_on_a_failing_declarative_assertion() {
    let mut summary = summary_with(Some(sample_response()));
    summary.declarative_results.push(TestResult::failed(
        "Status Eq 404",
        ScriptPhase::PostResponse,
        TestSource::Declarative,
        "期望 404，实际 200",
    ));
    assert!(!summary.passed());
}

#[test]
fn run_summary_with_no_assertions_still_depends_on_the_response() {
    let mut summary = summary_with(Some(sample_response()));
    summary.script_results.clear();
    summary.declarative_results.clear();
    assert!(summary.passed());
    summary.http = None;
    assert!(!summary.passed());
}

// ---------------------------------------------------------------------------
// 10. counts / all_results
// ---------------------------------------------------------------------------

#[test]
fn counts_span_both_tracks() {
    let mut summary = summary_with(Some(sample_response()));
    summary.script_results = vec![passing_script_result(), failing_result()];
    summary.declarative_results = vec![
        TestResult::passed("a", ScriptPhase::PostResponse, TestSource::Declarative),
        TestResult::failed(
            "b",
            ScriptPhase::PostResponse,
            TestSource::Declarative,
            "no",
        ),
        TestResult::passed("c", ScriptPhase::PostResponse, TestSource::Declarative),
    ];
    assert_eq!(summary.counts(), (3, 2));
    assert_eq!(summary.all_results().len(), 5);
}

#[test]
fn counts_are_zero_for_an_empty_summary() {
    let summary = RunSummary {
        http: None,
        script_error: None,
        script_results: Vec::new(),
        declarative_results: Vec::new(),
        console: Vec::new(),
    };
    assert_eq!(summary.counts(), (0, 0));
    assert!(summary.all_results().is_empty());
}

#[test]
fn all_results_orders_script_track_first() {
    let mut summary = summary_with(Some(sample_response()));
    summary.script_results = vec![passing_script_result()];
    summary.declarative_results = vec![TestResult::passed(
        "declarative",
        ScriptPhase::PostResponse,
        TestSource::Declarative,
    )];
    let sources: Vec<TestSource> = summary
        .all_results()
        .iter()
        .map(|result| result.source)
        .collect();
    assert_eq!(sources, vec![TestSource::Script, TestSource::Declarative]);
}
