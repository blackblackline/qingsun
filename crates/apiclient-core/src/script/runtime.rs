//! The QuickJS execution engine.
//!
//! ## Why a *synchronous* runtime on a blocking thread
//!
//! QuickJS is a synchronous engine. [`rquickjs::AsyncRuntime`] exists, but it
//! drags in the `futures`/`parallel` machinery and ties every value to an
//! executor lifetime. Instead each run owns a fresh [`rquickjs::Runtime`] and
//! does all of its work on an independently supervised worker thread. Its
//! lifetime is separate from the caller's Tokio runtime so dropping that
//! runtime cannot wait on an unresponsive interpreter. A `!Send` QuickJS
//! runtime never crosses an `.await`.
//!
//! ## The execution loop
//!
//! [`rquickjs::Promise::finish`] drives the QuickJS job queue and returns
//! [`rquickjs::Error::WouldBlock`] once that queue drains without the promise
//! settling. "No more work can happen inside the engine" is precisely the
//! point at which host timers become runnable, so the loop alternates:
//!
//! 1. `finish()` — run microtasks until the queue is empty.
//! 2. On `WouldBlock`, fire every due entry of [`HostTimers`].
//! 3. If nothing is due but a timer is outstanding, sleep until the earliest
//!    deadline (bounded, so cancellation stays responsive) and repeat.
//! 4. Once all timers and async assertions have settled, the host resolves
//!    the driver promise and the next `finish()` returns `Ok`.
//!
//! Every iteration re-checks the deadline and the cancellation token, and the
//! QuickJS interrupt handler checks them as well, so both also stop a script
//! that never yields (`while (true) {}`).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rquickjs::{Context, Ctx, Error as QuickJsError, Exception, Function, Promise, Runtime, Value};

use super::bridge::{
    BOOTSTRAP_JS, CONSOLE_GLOBAL, DRIVER_JS, DRIVER_TIMER_ID, TESTS_GLOBAL, VARS_GLOBAL,
};
use super::cancel::CancellationToken;
use super::context::{ScopeSnapshot, ScriptError, ScriptInput, ScriptOutput};
use super::host_timers::HostTimers;
use super::worker::{Clock, WORKERS};
use crate::model::{ScriptPhase, TestResult, TestSource};

/// Default QuickJS heap ceiling: 8 MiB.
pub const DEFAULT_MEMORY_LIMIT: usize = 8 * 1024 * 1024;
/// Default QuickJS stack ceiling: 1 MiB.
pub const DEFAULT_STACK_LIMIT: usize = 1024 * 1024;
/// Default wall-clock budget for one script.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// Longest the host loop sleeps between deadline/cancellation checks.
const MAX_IDLE_SLICE: Duration = Duration::from_millis(5);

/// Upper bound on timer firings, so a script that endlessly reschedules a
/// zero-delay timer cannot spin the loop hot before the deadline lands.
const MAX_TIMER_FIRINGS: usize = 100_000;

/// Reusable script engine configuration.
///
/// Cheap to clone. Each [`ScriptEngine::execute`] call creates its own
/// isolated QuickJS runtime, so no script state survives between runs.
#[derive(Clone, Debug)]
pub struct ScriptEngine {
    memory_bytes: usize,
    stack_bytes: usize,
    timeout: Duration,
}

impl Default for ScriptEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl ScriptEngine {
    /// An engine with the documented default limits.
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_MEMORY_LIMIT, DEFAULT_STACK_LIMIT, DEFAULT_TIMEOUT)
    }

    /// An engine with explicit limits. `timeout` starts after host setup.
    pub fn with_limits(memory_bytes: usize, stack_bytes: usize, timeout: Duration) -> Self {
        Self {
            memory_bytes,
            stack_bytes,
            timeout,
        }
    }

    /// The configured heap ceiling, in bytes.
    pub fn memory_limit(&self) -> usize {
        self.memory_bytes
    }

    /// The configured stack ceiling, in bytes.
    pub fn stack_limit(&self) -> usize {
        self.stack_bytes
    }

    /// The configured wall-clock budget.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Runs `source` and returns the variable/console envelope.
    pub async fn execute(
        &self,
        source: &str,
        input: ScriptInput,
        cancel: CancellationToken,
    ) -> Result<ScriptOutput, ScriptError> {
        if cancel.is_cancelled() {
            return Err(ScriptError::Cancelled);
        }
        let engine = self.clone();
        let source = source.to_owned();
        WORKERS
            .run(cancel, move |clock, stop| {
                engine.run_blocking(&source, input, stop, clock)
            })
            .await
    }

    /// The synchronous half of [`ScriptEngine::execute`].
    fn run_blocking(
        &self,
        source: &str,
        input: ScriptInput,
        cancel: CancellationToken,
        clock: Arc<Clock>,
    ) -> Result<ScriptOutput, ScriptError> {
        // Honour a token that was already cancelled before any engine exists,
        // so setup work never runs on behalf of a dead request.
        if cancel.is_cancelled() {
            return Err(ScriptError::Cancelled);
        }

        let runtime = Runtime::new()
            .map_err(|error| ScriptError::Runtime(format!("could not create runtime: {error}")))?;

        runtime.set_memory_limit(self.memory_bytes);
        runtime.set_max_stack_size(self.stack_bytes);

        let interrupt_clock = Arc::clone(&clock);
        let interrupt_token = cancel.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || {
            interrupt_token.is_cancelled() || interrupt_clock.expired()
        })));

        // Unhandled rejections are recorded rather than silently dropped.
        let rejections = Arc::new(Mutex::new(Vec::<String>::new()));
        runtime
            .set_host_promise_rejection_tracker(Some(rejection_tracker(Arc::clone(&rejections))));

        let context = Context::full(&runtime).map_err(|error| {
            ScriptError::Runtime(format!("could not create script context: {error}"))
        })?;

        let mut output =
            context.with(|ctx| self.run_in_context(&ctx, source, input, &cancel, &clock))?;

        // Unhandled rejections are informational for this task: they surface as
        // console lines instead of failing the whole run.
        if let Ok(mut guarded) = rejections.lock() {
            for message in guarded.drain(..) {
                output
                    .console
                    .push(format!("[unhandled rejection] {message}"));
            }
        }

        Ok(output)
    }

    /// Everything that has to happen while the runtime lock is held.
    fn run_in_context(
        &self,
        ctx: &Ctx<'_>,
        source: &str,
        input: ScriptInput,
        cancel: &CancellationToken,
        clock: &Clock,
    ) -> Result<ScriptOutput, ScriptError> {
        let timers: Arc<Mutex<HostTimers>> = Arc::new(Mutex::new(HostTimers::new()));

        self.install_boot(ctx, &input)?;
        self.install_host(ctx, Arc::clone(&timers))?;

        // The driver promise must exist before any user code can create timers.
        let driver: rquickjs::Result<Promise<'_>> = ctx.eval(DRIVER_JS);
        let driver = driver.map_err(|error| runtime_error(ctx, error))?;

        // The bootstrap script's own return value is irrelevant; only its side
        // effects on the global object matter.
        let bootstrap: rquickjs::Result<Value<'_>> = ctx.eval(BOOTSTRAP_JS);
        bootstrap.map_err(|error| runtime_error(ctx, error))?;
        let tests_pending: Function<'_> = ctx
            .eval("globalThis.__drive.testsPending")
            .map_err(|error| runtime_error(ctx, error))?;

        // ---- user script ---------------------------------------------------
        // Arm the script budget now: host setup is done, so the remaining
        // time belongs to the script alone.
        if cancel.is_cancelled() {
            return Err(ScriptError::Cancelled);
        }
        let deadline = clock.arm(self.timeout)?;

        let evaluated: rquickjs::Result<Value<'_>> = ctx.eval(source);
        if let Err(error) = evaluated {
            // Distinguish "the engine was interrupted" from a real script bug.
            if is_expired(deadline, cancel) {
                return Err(elapsed_error(deadline, cancel));
            }
            return Err(runtime_error(ctx, error));
        }

        // ---- drive the job queue together with the host timer queue --------
        let run_timer: rquickjs::Result<Function<'_>> = ctx.eval("globalThis.__timers.run");
        let run_timer = run_timer.map_err(|error| runtime_error(ctx, error))?;
        let resolve_driver: rquickjs::Result<Function<'_>> = ctx.eval("globalThis.__drive.resolve");
        let resolve_driver = resolve_driver.map_err(|error| runtime_error(ctx, error))?;

        let mut firings = 0usize;
        let mut driver_resolved = false;

        loop {
            if cancel.is_cancelled() {
                return Err(ScriptError::Cancelled);
            }
            if Instant::now() >= deadline {
                return Err(ScriptError::Timeout);
            }

            match driver.finish::<i32>() {
                Ok(_) => break,
                Err(QuickJsError::WouldBlock) => {
                    // No microtask can make progress any more, so host timers
                    // are the only remaining source of work.
                    let due = lock(&timers).due_now(Instant::now());

                    if !due.is_empty() {
                        firings = firings.saturating_add(due.len());
                        if firings > MAX_TIMER_FIRINGS {
                            return Err(ScriptError::Timeout);
                        }
                        for id in due {
                            // The lock is not held across `run`: the callback
                            // may itself call `setTimeout`. Ids cross into JS
                            // as numbers, exactly like `setTimeout` handed them
                            // out.
                            if let Err(error) = run_timer.call::<_, Value<'_>>((id as f64,)) {
                                if is_expired(deadline, cancel) {
                                    return Err(elapsed_error(deadline, cancel));
                                }
                                return Err(runtime_error(ctx, error));
                            }
                        }
                        continue;
                    }

                    let (next_due, any_pending) = {
                        let guard = lock(&timers);
                        (guard.next_due(), !guard.is_empty())
                    };

                    match (next_due, any_pending) {
                        (Some(next_due), _) => {
                            // Sleep until the earliest timer, but never so long
                            // that cancellation or the deadline goes unnoticed.
                            let nap = next_due
                                .saturating_duration_since(Instant::now())
                                .min(MAX_IDLE_SLICE);
                            if nap > Duration::ZERO {
                                std::thread::sleep(nap);
                            }
                        }
                        (None, false) => {
                            // No timers does not imply an async test passed.
                            // An unresolved test is still subject to the
                            // original deadline and to request cancellation.
                            if tests_pending
                                .call::<_, bool>(())
                                .map_err(|error| runtime_error(ctx, error))?
                            {
                                std::thread::sleep(MAX_IDLE_SLICE);
                                continue;
                            }
                            if !driver_resolved {
                                resolve_driver
                                    .call::<_, ()>(())
                                    .map_err(|error| runtime_error(ctx, error))?;
                                driver_resolved = true;
                            }
                        }
                        (None, true) => {
                            // Defensive: a timer is recorded without a due time.
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    }
                }
                Err(error) => {
                    if is_expired(deadline, cancel) {
                        return Err(elapsed_error(deadline, cancel));
                    }
                    return Err(runtime_error(ctx, error));
                }
            }
        }

        // ---- take the results out of the sandbox ---------------------------
        let phase = input.phase;
        let output = ScriptOutput {
            vars: read_vars(ctx).unwrap_or_else(|| input.vars.clone()),
            console: read_console(ctx).unwrap_or_default(),
            tests: read_tests(ctx, phase),
        };

        // Best-effort cleanup; a throwing leftover job cannot change the
        // envelope that was already captured.
        let _ = ctx.drain_jobs();
        ctx.run_gc();

        tracing::trace!(
            outstanding_timers = lock(&timers).len(),
            console_lines = output.console.len(),
            "script execution finished"
        );

        Ok(output)
    }

    /// Installs `globalThis.__boot`, the data the JS prelude reads.
    fn install_boot(&self, ctx: &Ctx<'_>, input: &ScriptInput) -> Result<(), ScriptError> {
        let boot = serde_json::json!({
            "vars": input.vars.to_json(),
            "eventName": input.phase_name(),
            "phase": input.phase_name(),
            "request": input.request.clone(),
            "response": input.response.clone(),
        });

        let parsed = ctx
            .json_parse(boot.to_string())
            .map_err(|error| runtime_error(ctx, error))?;

        ctx.globals()
            .set("__boot", parsed)
            .map_err(|error| runtime_error(ctx, error))
    }

    /// Installs `globalThis.__host`, the Rust callbacks JavaScript may call.
    fn install_host(
        &self,
        ctx: &Ctx<'_>,
        timers: Arc<Mutex<HostTimers>>,
    ) -> Result<(), ScriptError> {
        let host = rquickjs::Object::new(ctx.clone()).map_err(|error| runtime_error(ctx, error))?;

        let schedule_store = Arc::clone(&timers);
        let schedule = Function::new(ctx.clone(), move |id: f64, delay_ms: f64| {
            let id = id as u64;
            if id == DRIVER_TIMER_ID {
                // Reserved for the host; ignore a script that guesses it.
                return;
            }
            let millis = if delay_ms.is_finite() && delay_ms > 0.0 {
                delay_ms.min(60_000.0)
            } else {
                0.0
            };
            let due = Instant::now() + Duration::from_millis(millis as u64);
            lock(&schedule_store).schedule(due, id);
        })
        .map_err(|error| runtime_error(ctx, error))?;

        let clear_store = Arc::clone(&timers);
        let clear = Function::new(ctx.clone(), move |id: f64| {
            lock(&clear_store).clear(id as u64);
        })
        .map_err(|error| runtime_error(ctx, error))?;

        host.set("setTimeout", schedule)
            .map_err(|error| runtime_error(ctx, error))?;
        host.set("clearTimeout", clear)
            .map_err(|error| runtime_error(ctx, error))?;

        ctx.globals()
            .set("__host", host)
            .map_err(|error| runtime_error(ctx, error))
    }
}

/// Builds the promise-rejection tracker with an explicit higher-ranked type, so
/// the closure is usable for every `'js` the runtime hands it.
/// Signature of the host promise-rejection tracker handed to rquickjs.
type RejectionTracker = Box<dyn for<'js> Fn(Ctx<'js>, Value<'js>, Value<'js>, bool) + Send>;

fn rejection_tracker(sink: Arc<Mutex<Vec<String>>>) -> RejectionTracker {
    Box::new(move |ctx, _promise, reason, handled| {
        if handled {
            return;
        }
        let message = describe_value(&ctx, &reason);
        if let Ok(mut guarded) = sink.lock() {
            guarded.push(message);
        }
    })
}

/// Locks a store, treating poisoning as recoverable: the data is plain, and a
/// previous panic must not wedge later runs.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn is_expired(deadline: Instant, cancel: &CancellationToken) -> bool {
    cancel.is_cancelled() || Instant::now() >= deadline
}

fn elapsed_error(deadline: Instant, cancel: &CancellationToken) -> ScriptError {
    if cancel.is_cancelled() {
        ScriptError::Cancelled
    } else if Instant::now() >= deadline {
        ScriptError::Timeout
    } else {
        ScriptError::Runtime("script did not complete".to_string())
    }
}

/// Reads the live variable mirror back out of the sandbox.
fn read_vars(ctx: &Ctx<'_>) -> Option<ScopeSnapshot> {
    let text: rquickjs::Result<String> =
        ctx.eval(format!("JSON.stringify(globalThis.{VARS_GLOBAL})"));
    let parsed: serde_json::Value = serde_json::from_str(&text.ok()?).ok()?;
    Some(ScopeSnapshot::from_json(&parsed))
}

/// Reads the console line buffer back out of the sandbox.
fn read_console(ctx: &Ctx<'_>) -> Option<Vec<String>> {
    let text: rquickjs::Result<String> =
        ctx.eval(format!("JSON.stringify(globalThis.{CONSOLE_GLOBAL})"));
    serde_json::from_str(&text.ok()?).ok()
}

/// Reads the `pm.test` records back out of the sandbox.
///
/// The JS side records `{name, passed, error}` triples; the host stamps each
/// with the phase and the script source, so the UI can attribute results. A
/// sandbox where the global is missing (older prelude, tampered script)
/// contributes no entries rather than failing the run.
fn read_tests(ctx: &Ctx<'_>, phase: ScriptPhase) -> Vec<TestResult> {
    let text: rquickjs::Result<String> =
        ctx.eval(format!("JSON.stringify(globalThis.{TESTS_GLOBAL} || [])"));
    let Ok(text) = text else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let Some(entries) = parsed.as_array() else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let name = entry.get("name")?.as_str()?.to_owned();
            let passed = entry.get("passed").and_then(|value| value.as_bool())?;
            let error = entry
                .get("error")
                .and_then(|value| value.as_str())
                .map(str::to_owned);
            Some(TestResult {
                name,
                phase,
                passed,
                error,
                actual: None,
                expected: None,
                source: TestSource::Script,
            })
        })
        .collect()
}

/// Renders a JavaScript value for diagnostics, without letting a hostile
/// `toJSON`/`toString` break the host.
fn describe_value<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> String {
    if let Some(object) = value.as_object()
        && let Some(exception) = Exception::from_object(object.clone())
    {
        // The message is what a script author needs to read; the stack alone
        // renders as "    at <eval> (eval_script:1:11)" and hides "boom".
        // Prefer the message, and append the stack only when both exist.
        match (exception.message(), exception.stack()) {
            (Some(message), Some(stack)) => {
                return truncate(format!(
                    "{message}
{stack}"
                ));
            }
            (Some(message), None) => return truncate(message),
            (None, Some(stack)) => return truncate(stack),
            (None, None) => {}
        }
    }

    if let Some(text) = ctx
        .json_stringify(value.clone())
        .ok()
        .flatten()
        .and_then(|string| string.to_string().ok())
    {
        return truncate(text);
    }

    "<unprintable value>".to_string()
}

fn truncate(mut text: String) -> String {
    const LIMIT: usize = 2000;
    if text.len() > LIMIT {
        // Keep the cut on a character boundary.
        let mut cut = LIMIT;
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push('…');
    }
    text
}

/// Maps a QuickJS failure onto the public error taxonomy.
fn runtime_error(ctx: &Ctx<'_>, error: QuickJsError) -> ScriptError {
    match error {
        QuickJsError::Allocation => ScriptError::OutOfMemory,
        QuickJsError::Exception => {
            let message = describe_value(ctx, &ctx.catch());
            if is_out_of_memory(&message) {
                ScriptError::OutOfMemory
            } else {
                ScriptError::Runtime(message)
            }
        }
        other => {
            let message = other.to_string();
            if is_out_of_memory(&message) {
                ScriptError::OutOfMemory
            } else {
                ScriptError::Runtime(message)
            }
        }
    }
}

fn is_out_of_memory(message: &str) -> bool {
    let lowered = message.to_ascii_lowercase();
    lowered.contains("out of memory") || lowered.contains("memory limit")
}
