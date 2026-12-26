//! Script sandbox: a QuickJS runtime with live variable mirrors.
//!
//! The module is split by responsibility:
//!
//! * [`context`] — the plain data crossing the boundary ([`ScriptInput`],
//!   [`ScriptOutput`], [`ScopeSnapshot`]) and the [`ScriptError`] taxonomy.
//! * [`bridge`] — the JavaScript prelude that builds `pm`, `console` and
//!   `setTimeout` on top of `globalThis.__vars`.
//! * [`host_timers`] — the host-side queue that backs `setTimeout`.
//! * [`cancel`] — the cooperative cancellation flag shared with the QuickJS
//!   interrupt handler.
//! * [`runtime`] — [`ScriptEngine`], which owns the runtime and drives the
//!   promise/job loop.
//!
//! # The live mirror
//!
//! Every variable layer is a plain JavaScript object on `globalThis.__vars`,
//! and each `pm.*` accessor reads and writes it directly. A write is visible to
//! the very next read inside the same script:
//!
//! ```js
//! pm.environment.set("t", "abc");
//! pm.environment.get("t"); // "abc"
//! ```
//!
//! Rust reads the mirror back exactly once, after the script has finished.

pub mod bridge;
pub mod cancel;
pub mod context;
pub mod host_timers;
pub mod runtime;
pub mod templates;
mod worker;

pub use cancel::CancellationToken;
pub use context::{ScopeSnapshot, ScriptError, ScriptInput, ScriptOutput};
pub use host_timers::HostTimers;
pub use runtime::{DEFAULT_MEMORY_LIMIT, DEFAULT_STACK_LIMIT, DEFAULT_TIMEOUT, ScriptEngine};
pub use templates::{ScriptTemplate, TEMPLATES, TemplatePhase, templates_for};
