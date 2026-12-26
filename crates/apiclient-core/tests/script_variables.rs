//! Task 7 acceptance tests: variable access, console capture and the guard
//! rails around the QuickJS sandbox.
//!
//! Each test builds a [`ScriptEngine`] and executes a short script, asserting on
//! the [`ScriptOutput`] envelope. Nothing here touches the network or the GUI.
//!
//! NOTE: this file has not been executed — the task environment has no shell and
//! cargo cannot run. It is written against the API documented in the brief.

use std::time::Duration;

use apiclient_core::model::ScriptPhase;
use apiclient_core::script::{
    CancellationToken, ScopeSnapshot, ScriptEngine, ScriptError, ScriptInput, ScriptOutput,
};
use apiclient_core::variable::Scope;

/// A short timeout, so a runaway script fails fast in tests.
fn quick_engine() -> ScriptEngine {
    ScriptEngine::with_limits(8 * 1024 * 1024, 1024 * 1024, Duration::from_millis(500))
}

/// Runs `source` in the pre-request phase with an empty variable snapshot.
async fn run(source: &str) -> Result<ScriptOutput, ScriptError> {
    run_with(
        source,
        ScriptInput::new(ScriptPhase::PreRequest, ScopeSnapshot::new()),
    )
    .await
}

async fn run_with(source: &str, input: ScriptInput) -> Result<ScriptOutput, ScriptError> {
    quick_engine()
        .execute(source, input, CancellationToken::new())
        .await
}

/// Reads a value the script parked in the `globals` layer, which these tests use
/// as a scratch pad for observed results.
fn observed<'a>(output: &'a ScriptOutput, key: &str) -> Option<&'a str> {
    output
        .vars
        .layer(Scope::Globals)
        .get(key)
        .map(String::as_str)
}

// 1. The live mirror takes effect immediately.
#[tokio::test]
async fn set_then_get_sees_the_new_value_immediately() {
    let output = run(r#"
        pm.environment.set("t", "abc");
        pm.globals.set("readBack", pm.environment.get("t"));
        "#)
    .await
    .expect("script should run");

    assert_eq!(observed(&output, "readBack"), Some("abc"));
    assert_eq!(
        output.vars.environment.get("t").map(String::as_str),
        Some("abc")
    );
}

// 1b. The same, proven from inside the script rather than only from Rust.
#[tokio::test]
async fn live_mirror_round_trips_within_one_script() {
    let output = run(r#"
        pm.environment.set("t", "abc");
        pm.globals.set("observed", pm.environment.get("t"));
        "#)
    .await
    .expect("script should run");

    assert_eq!(
        output.vars.globals.get("observed").map(String::as_str),
        Some("abc")
    );
    assert_eq!(
        output.vars.environment.get("t").map(String::as_str),
        Some("abc")
    );
}

// 2. An unset key reads as `undefined`, not as `""` and not as an error.
#[tokio::test]
async fn get_of_missing_key_is_undefined() {
    let output = run(r#"
        pm.globals.set("isUndefined", pm.environment.get("nope") === undefined);
        "#)
    .await
    .expect("script should run");

    assert_eq!(observed(&output, "isUndefined"), Some("true"));
}

// 3. `unset` removes the key, so `has` reports false.
#[tokio::test]
async fn unset_clears_the_key() {
    let output = run(r#"
        pm.environment.set("k", "v");
        pm.environment.unset("k");
        pm.globals.set("stillHas", pm.environment.has("k"));
        "#)
    .await
    .expect("script should run");

    assert_eq!(observed(&output, "stillHas"), Some("false"));
    assert!(!output.vars.environment.contains_key("k"));
}

// 4. Lookup precedence: local > data > environment > collection > globals.
#[tokio::test]
async fn lookup_prefers_local_across_all_five_layers() {
    let mut vars = ScopeSnapshot::new();
    vars.local.insert("same".into(), "local".into());
    vars.data.insert("same".into(), "data".into());
    vars.environment.insert("same".into(), "environment".into());
    vars.collection.insert("same".into(), "collection".into());
    vars.globals.insert("same".into(), "globals".into());

    let output = run_with(
        r#"
        pm.globals.set("winner", pm.variables.get("same"));
        "#,
        ScriptInput::new(ScriptPhase::PreRequest, vars),
    )
    .await
    .expect("script should run");

    assert_eq!(observed(&output, "winner"), Some("local"));
}

// 4b. Removing the winner reveals the next layer down.
#[tokio::test]
async fn removing_the_winner_reveals_the_next_layer() {
    let mut vars = ScopeSnapshot::new();
    vars.local.insert("same".into(), "local".into());
    vars.environment.insert("same".into(), "environment".into());

    let output = run_with(
        r#"
        pm.variables.unset("same");       // drops the local copy only
        pm.globals.set("next", pm.variables.get("same"));
        "#,
        ScriptInput::new(ScriptPhase::PreRequest, vars),
    )
    .await
    .expect("script should run");

    assert_eq!(observed(&output, "next"), Some("environment"));
}

// 5. `pm.variables.set` writes the local layer and nothing else.
#[tokio::test]
async fn variables_set_writes_only_local() {
    let output = run(r#"
        pm.variables.set("x", "1");
        pm.globals.set("envSaw", pm.environment.get("x") === undefined);
        "#)
    .await
    .expect("script should run");

    assert_eq!(observed(&output, "envSaw"), Some("true"));
    assert_eq!(output.vars.local.get("x").map(String::as_str), Some("1"));
    assert!(!output.vars.environment.contains_key("x"));
}

// 6. The envelope carries every layer's final values.
#[tokio::test]
async fn output_envelope_carries_all_five_layers() {
    let mut vars = ScopeSnapshot::new();
    vars.local.insert("l".into(), "1".into());
    vars.data.insert("d".into(), "2".into());
    vars.collection.insert("c".into(), "3".into());
    vars.globals.insert("g".into(), "4".into());

    let output = run_with(
        r#"
        pm.environment.set("added", "5");
        "#,
        ScriptInput::new(ScriptPhase::PreRequest, vars),
    )
    .await
    .expect("script should run");

    assert_eq!(
        output.vars.environment.get("added").map(String::as_str),
        Some("5")
    );
    assert_eq!(output.vars.local.get("l").map(String::as_str), Some("1"));
    assert_eq!(output.vars.data.get("d").map(String::as_str), Some("2"));
    assert_eq!(
        output.vars.collection.get("c").map(String::as_str),
        Some("3")
    );
    assert_eq!(output.vars.globals.get("g").map(String::as_str), Some("4"));
}

// 7. `replaceIn` renders against the live mirror and keeps unknowns verbatim.
#[tokio::test]
async fn replace_in_uses_the_live_mirror_and_keeps_unknowns() {
    let output = run(r#"
        pm.environment.set("a", "first");
        pm.globals.set("early", pm.variables.replaceIn("{{a}}"));

        pm.environment.set("a", "second");
        pm.globals.set("late", pm.variables.replaceIn("{{a}}"));

        pm.globals.set("unknown", pm.variables.replaceIn("{{missing}}"));
        pm.globals.set("empty", pm.variables.replaceIn("{{}}"));
        "#)
    .await
    .expect("script should run");

    assert_eq!(observed(&output, "early"), Some("first"));
    assert_eq!(observed(&output, "late"), Some("second"));
    assert_eq!(observed(&output, "unknown"), Some("{{missing}}"));
    assert_eq!(observed(&output, "empty"), Some("{{}}"));
}

// 8. `console.log` lands in the envelope.
#[tokio::test]
async fn console_log_is_captured() {
    let output = run(r#"
        console.log("hi");
        console.warn("careful");
        console.error("broken");
        "#)
    .await
    .expect("script should run");

    assert!(
        output.console.contains(&"hi".to_string()),
        "{:?}",
        output.console
    );
    assert!(output.console.contains(&"careful".to_string()));
    assert!(output.console.contains(&"broken".to_string()));
}

// 9. `pm.info.eventName` reflects the phase.
#[tokio::test]
async fn event_name_is_prerequest_in_the_pre_request_phase() {
    let output = run(r#"
        pm.globals.set("event", pm.info.eventName);
        "#)
    .await
    .expect("script should run");

    assert_eq!(observed(&output, "event"), Some("prerequest"));
}

// 9b. ...and `test` after a response.
#[tokio::test]
async fn event_name_is_test_in_the_post_response_phase() {
    let mut input = ScriptInput::new(ScriptPhase::PostResponse, ScopeSnapshot::new());
    input.response = Some(serde_json::json!({ "status": 200 }));

    let output = run_with(
        r#"
        pm.globals.set("event", pm.info.eventName);
        "#,
        input,
    )
    .await
    .expect("script should run");

    assert_eq!(observed(&output, "event"), Some("test"));
}

// 10. A busy loop is stopped by the deadline.
#[tokio::test]
async fn busy_loop_times_out() {
    let engine =
        ScriptEngine::with_limits(8 * 1024 * 1024, 1024 * 1024, Duration::from_millis(100));

    let result = engine
        .execute(
            "while (true) {}",
            ScriptInput::new(ScriptPhase::PreRequest, ScopeSnapshot::new()),
            CancellationToken::new(),
        )
        .await;

    assert!(matches!(&result, Err(ScriptError::Timeout)), "{result:?}");
}

// 10b. The script budget covers the script, not the host setup.
//
// Creating the QuickJS runtime and injecting the `pm.*` prelude plus the
// Chai subset is host work. When that setup is charged against the script
// deadline, an ordinary script is reported as "Timeout" on a loaded machine —
// the failure lands in `execute` before the user's code did anything, and the
// script itself is innocent.
//
// The budget must therefore be armed only once the user's script starts.
//
// The test makes the setup deterministic instead of relying on a CPU race: a
// large request snapshot makes `install_boot` (a JSON parse of the whole
// snapshot) slow — roughly 70 ms — while the script stays trivial. With a
// 50 ms budget the setup alone overruns the deadline, so a run that charges
// setup to the script fails, and a run that does not, passes.
#[tokio::test]
async fn host_setup_is_not_charged_to_the_script_budget() {
    // A snapshot big enough that parsing it costs more than the budget.
    let bulky = "x".repeat(2 * 1024 * 1024);
    let mut input = ScriptInput::new(ScriptPhase::PreRequest, ScopeSnapshot::new());
    input.request = serde_json::json!({ "method": "GET", "url": bulky });

    // The heap must hold the snapshot, so this run gets a larger ceiling than
    // the product default; the deadline is what is under test, not the heap.
    let engine =
        ScriptEngine::with_limits(64 * 1024 * 1024, 1024 * 1024, Duration::from_millis(50));

    let result = engine
        .execute("var x = 1;", input, CancellationToken::new())
        .await;

    assert!(
        result.is_ok(),
        "a trivial script must not time out because the host setup was slow: {result:?}"
    );
}

// 11. A pre-cancelled token short-circuits the run.
#[tokio::test]
async fn pre_cancelled_token_reports_cancelled() {
    let cancel = CancellationToken::new();
    cancel.cancel();

    let result = quick_engine()
        .execute(
            "pm.environment.set('t', 'never');",
            ScriptInput::new(ScriptPhase::PreRequest, ScopeSnapshot::new()),
            cancel,
        )
        .await;

    assert!(matches!(&result, Err(ScriptError::Cancelled)), "{result:?}");
}

// 11b. Cancelling during a busy loop also wins.
#[tokio::test]
async fn cancellation_interrupts_a_running_script() {
    let engine = ScriptEngine::with_limits(8 * 1024 * 1024, 1024 * 1024, Duration::from_secs(30));
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();

    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        trigger.cancel();
    });

    let result = engine
        .execute(
            "while (true) {}",
            ScriptInput::new(ScriptPhase::PreRequest, ScopeSnapshot::new()),
            cancel,
        )
        .await;

    assert!(matches!(&result, Err(ScriptError::Cancelled)), "{result:?}");
}

// 12. A huge allocation fails cleanly instead of killing the process.
#[tokio::test]
async fn oversized_allocation_fails_without_crashing() {
    let result = quick_engine()
        .execute(
            "new Array(1e8).fill(1);",
            ScriptInput::new(ScriptPhase::PreRequest, ScopeSnapshot::new()),
            CancellationToken::new(),
        )
        .await;

    match result {
        Err(ScriptError::OutOfMemory) => {}
        // Some builds surface the allocation failure as a plain exception.
        Err(ScriptError::Runtime(message)) => {
            assert!(
                message.to_ascii_lowercase().contains("memory")
                    || message.to_ascii_lowercase().contains("allocation"),
                "unexpected runtime error: {message}"
            );
        }
        other => panic!("expected an out-of-memory style error, got {other:?}"),
    }
}

// 13. Each run gets a brand-new runtime: no globals leak across runs.
#[tokio::test]
async fn runs_do_not_share_a_runtime() {
    let engine = quick_engine();

    engine
        .execute(
            "globalThis.__leak = 'from-first';",
            ScriptInput::new(ScriptPhase::PreRequest, ScopeSnapshot::new()),
            CancellationToken::new(),
        )
        .await
        .expect("first run should succeed");

    let second = engine
        .execute(
            "pm.globals.set('leaked', typeof globalThis.__leak);",
            ScriptInput::new(ScriptPhase::PreRequest, ScopeSnapshot::new()),
            CancellationToken::new(),
        )
        .await
        .expect("second run should succeed");

    assert_eq!(observed(&second, "leaked"), Some("undefined"));
}

// 14. A syntax error surfaces as `Runtime`, mentioning the problem.
#[tokio::test]
async fn syntax_error_reports_a_runtime_error() {
    let result = run("let = ;").await;

    match result {
        Err(ScriptError::Runtime(message)) => {
            assert!(
                !message.trim().is_empty(),
                "error message should not be empty"
            );
        }
        other => panic!("expected Err(Runtime), got {other:?}"),
    }
}

// 15. A plain `throw` is reported with its message.
#[tokio::test]
async fn thrown_error_carries_its_message() {
    let result = run("throw new Error('boom');").await;

    match result {
        Err(ScriptError::Runtime(message)) => assert!(message.contains("boom"), "{message}"),
        other => panic!("expected Err(Runtime), got {other:?}"),
    }
}

// 16. `setTimeout` callbacks run, and the host loop settles afterwards.
#[tokio::test]
async fn zero_delay_timer_runs() {
    let output = run(r#"
        setTimeout(function () {
            pm.environment.set("fired", "yes");
        }, 0);
        "#)
    .await
    .expect("script should run");

    assert_eq!(
        output.vars.environment.get("fired").map(String::as_str),
        Some("yes")
    );
}

// 17. A cleared timer never fires.
#[tokio::test]
async fn cleared_timer_does_not_run() {
    let output = run(r#"
        var id = setTimeout(function () {
            pm.environment.set("fired", "yes");
        }, 0);
        clearTimeout(id);
        "#)
    .await
    .expect("script should run");

    assert!(!output.vars.environment.contains_key("fired"));
}

// 18. Timers scheduled from inside a timer still drain.
#[tokio::test]
async fn nested_timers_drain() {
    let output = run(r#"
        setTimeout(function () {
            pm.environment.set("first", "1");
            setTimeout(function () {
                pm.environment.set("second", "2");
            }, 0);
        }, 0);
        "#)
    .await
    .expect("script should run");

    assert_eq!(
        output.vars.environment.get("first").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        output.vars.environment.get("second").map(String::as_str),
        Some("2")
    );
}

// 19. An immediately-settled script needs no timer at all.
#[tokio::test]
async fn empty_script_succeeds() {
    let output = run("").await.expect("empty script should run");
    assert!(output.console.is_empty());
    assert!(output.tests.is_empty());
}

// 20. Values written by `set` are stringified, matching the scope model.
#[tokio::test]
async fn set_stringifies_non_string_values() {
    let output = run(r#"
        pm.environment.set("n", 42);
        pm.environment.set("b", true);
        "#)
    .await
    .expect("script should run");

    assert_eq!(
        output.vars.environment.get("n").map(String::as_str),
        Some("42")
    );
    assert_eq!(
        output.vars.environment.get("b").map(String::as_str),
        Some("true")
    );
}
