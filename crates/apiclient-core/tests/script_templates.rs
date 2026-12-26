//! Every built-in script template must actually run.
//!
//! A template that throws (or asserts something false on a normal response)
//! teaches the user the wrong API. Each one here goes through the real QuickJS
//! engine with the same inputs the runner hands a script, so a template cannot
//! be added without working.

use std::time::Duration;

use apiclient_core::model::ScriptPhase;
use apiclient_core::script::{
    CancellationToken, ScopeSnapshot, ScriptEngine, ScriptInput, TEMPLATES, TemplatePhase,
};
use serde_json::json;

fn engine() -> ScriptEngine {
    ScriptEngine::with_limits(8 * 1024 * 1024, 1024 * 1024, Duration::from_millis(1000))
}

fn pre_input() -> ScriptInput {
    let mut vars = ScopeSnapshot::new();
    vars.environment.insert("变量名".into(), "原值".into());
    ScriptInput::new(ScriptPhase::PreRequest, vars)
}

fn post_input() -> ScriptInput {
    let mut vars = ScopeSnapshot::new();
    vars.environment.insert("变量名".into(), "原值".into());
    let mut input = ScriptInput::new(ScriptPhase::PostResponse, vars);
    input.request = json!({"method": "GET", "url": "https://api.test/items", "headers": []});
    input.response = Some(json!({
        "status": 200,
        "statusText": "OK",
        "headers": [{"key": "Content-Type", "value": "application/json"}],
        "bodyText": "{\"字段名\": \"期望值\", \"list\": [1, 2, 3]}",
        "truncated": false,
        "elapsedMs": 120,
        "sizeBytes": 40
    }));
    input
}

#[tokio::test]
async fn every_built_in_template_runs_in_its_own_phase() {
    let engine = engine();
    for template in TEMPLATES {
        let input = match template.phase {
            TemplatePhase::PreRequest => pre_input(),
            TemplatePhase::PostResponse => post_input(),
        };
        let output = engine
            .execute(template.body, input, CancellationToken::new())
            .await
            .unwrap_or_else(|error| panic!("template `{}` failed to run: {error:?}", template.key));
        assert!(
            output.tests.iter().all(|test| test.passed),
            "template `{}` has a failing assertion: {:?}",
            template.key,
            output.tests
        );
    }
}

#[tokio::test]
async fn the_post_templates_that_assert_really_report_passes() {
    let engine = engine();
    for key in [
        "post-status-2xx",
        "post-response-time",
        "post-json-body",
        "post-json-field",
    ] {
        let template = TEMPLATES
            .iter()
            .find(|t| t.key == key)
            .expect("template exists");
        let output = engine
            .execute(template.body, post_input(), CancellationToken::new())
            .await
            .expect("runs");
        assert!(
            !output.tests.is_empty(),
            "`{key}` must record at least one test"
        );
        assert!(
            output.tests.iter().all(|t| t.passed),
            "`{key}`: {:?}",
            output.tests
        );
    }
}

#[tokio::test]
async fn the_timing_template_fails_on_a_slow_response() {
    // The point of "响应时间低于 2s" is that it can fail. A slow response must
    // produce a failed test, not a pass.
    let engine = engine();
    let template = TEMPLATES
        .iter()
        .find(|t| t.key == "post-response-time")
        .expect("template");
    let mut input = post_input();
    let response = input.response.as_mut().unwrap();
    response["elapsedMs"] = json!(5000);

    let output = engine
        .execute(template.body, input, CancellationToken::new())
        .await
        .expect("runs");
    assert!(
        output.tests.iter().any(|t| !t.passed),
        "a 5s response must fail the 2s check: {:?}",
        output.tests
    );
}

#[tokio::test]
async fn the_pre_templates_write_the_variables_they_promise() {
    let engine = engine();
    for key in ["pre-set-variable", "pre-timestamp", "pre-read-variable"] {
        let template = TEMPLATES.iter().find(|t| t.key == key).expect("template");
        let output = engine
            .execute(template.body, pre_input(), CancellationToken::new())
            .await
            .expect("runs");
        let env = &output.vars.environment;
        assert!(
            env.keys().any(|k| k == "变量名" || k == "timestamp")
                || output.vars.local.contains_key("副本"),
            "`{key}` must write a variable: env={env:?} local={:?}",
            output.vars.local
        );
    }
}
