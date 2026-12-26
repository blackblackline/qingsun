//! Script engine: variable scopes, console output and error taxonomy.
//!
//! This module holds the plain data that crosses the QuickJS boundary. The
//! engine itself lives in [`super::runtime`]; the JavaScript bindings it
//! installs live in [`super::bridge`].

use std::collections::BTreeMap;
use std::fmt;

use crate::model::{ScriptPhase, TestResult};
use crate::variable::Scope;

/// A full snapshot of the five variable layers, in plain string form.
///
/// The snapshot is the wire format between Rust and the live mirror inside the
/// script sandbox: it is serialised into `globalThis.__vars` before the script
/// runs and read back afterwards.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeSnapshot {
    /// Per-request script variables; the highest precedence layer.
    pub local: BTreeMap<String, String>,
    /// Values captured from responses (legacy `data` layer).
    pub data: BTreeMap<String, String>,
    /// A selected environment.
    pub environment: BTreeMap<String, String>,
    /// Variables attached to the collection.
    pub collection: BTreeMap<String, String>,
    /// Global variables; the lowest precedence layer.
    pub globals: BTreeMap<String, String>,
}

impl ScopeSnapshot {
    /// An empty snapshot.
    pub fn new() -> Self {
        Self::default()
    }

    /// The layer for `scope`.
    pub fn layer(&self, scope: Scope) -> &BTreeMap<String, String> {
        match scope {
            Scope::Local => &self.local,
            Scope::Data => &self.data,
            Scope::Environment => &self.environment,
            Scope::Collection => &self.collection,
            Scope::Globals => &self.globals,
        }
    }

    /// The layer for `scope`, mutably.
    pub fn layer_mut(&mut self, scope: Scope) -> &mut BTreeMap<String, String> {
        match scope {
            Scope::Local => &mut self.local,
            Scope::Data => &mut self.data,
            Scope::Environment => &mut self.environment,
            Scope::Collection => &mut self.collection,
            Scope::Globals => &mut self.globals,
        }
    }

    /// The name used for this scope inside the JavaScript mirror.
    pub fn scope_name(scope: Scope) -> &'static str {
        match scope {
            Scope::Local => "local",
            Scope::Data => "data",
            Scope::Environment => "environment",
            Scope::Collection => "collection",
            Scope::Globals => "globals",
        }
    }

    fn scope_from_name(name: &str) -> Option<Scope> {
        Scope::ALL
            .into_iter()
            .find(|scope| Self::scope_name(*scope) == name)
    }

    /// Serialises every layer as a JSON object of objects.
    pub fn to_json(&self) -> serde_json::Value {
        let mut layers = serde_json::Map::new();
        for scope in Scope::ALL {
            let entries: serde_json::Map<String, serde_json::Value> = self
                .layer(scope)
                .iter()
                .map(|(key, value)| (key.clone(), serde_json::Value::String(value.clone())))
                .collect();
            layers.insert(
                Self::scope_name(scope).to_string(),
                serde_json::Value::Object(entries),
            );
        }
        serde_json::Value::Object(layers)
    }

    /// Rebuilds a snapshot from the JSON read back out of the sandbox.
    ///
    /// Unknown layers and non-object entries are ignored: a script may have
    /// replaced `globalThis.__vars` with anything, and the host should degrade
    /// to "that layer is empty" instead of failing the whole run.
    pub fn from_json(value: &serde_json::Value) -> Self {
        let mut snapshot = Self::default();
        let Some(layers) = value.as_object() else {
            return snapshot;
        };
        for (name, entries) in layers {
            let Some(scope) = Self::scope_from_name(name) else {
                continue;
            };
            let Some(entries) = entries.as_object() else {
                continue;
            };
            let target = snapshot.layer_mut(scope);
            for (key, value) in entries {
                let text = match value {
                    serde_json::Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                target.insert(key.clone(), text);
            }
        }
        snapshot
    }
}

/// Everything one script execution needs.
#[derive(Clone, Debug)]
pub struct ScriptInput {
    /// Which half of the request lifecycle produced this script.
    pub phase: ScriptPhase,
    /// Request snapshot (JSON) handed to the JavaScript `pm` object.
    pub request: serde_json::Value,
    /// Response snapshot; `None` for the pre-request phase.
    pub response: Option<serde_json::Value>,
    /// The five variable layers, as they stood before the script ran.
    pub vars: ScopeSnapshot,
}

impl ScriptInput {
    /// Builds an input that carries only a variable snapshot.
    pub fn new(phase: ScriptPhase, vars: ScopeSnapshot) -> Self {
        Self {
            phase,
            request: serde_json::Value::Object(serde_json::Map::new()),
            response: None,
            vars,
        }
    }

    /// `"prerequest"` or `"test"`, matching the Postman naming.
    pub fn phase_name(&self) -> &'static str {
        match self.phase {
            ScriptPhase::PreRequest => "prerequest",
            ScriptPhase::PostResponse => "test",
        }
    }
}

/// What one script execution produced.
#[derive(Clone, Debug, Default)]
pub struct ScriptOutput {
    /// The five layers as the script left them; the host writes these back
    /// over its scope stack.
    pub vars: ScopeSnapshot,
    /// Everything the script printed through `console`.
    pub console: Vec<String>,
    /// Script assertions. Populated from Task 9 onwards; empty for now.
    pub tests: Vec<TestResult>,
}

/// Why a script did not produce output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptError {
    /// The script threw, or failed to compile.
    Runtime(String),
    /// The script exceeded its wall-clock budget.
    Timeout,
    /// The caller cancelled the run.
    Cancelled,
    /// The QuickJS heap or stack was exhausted.
    OutOfMemory,
}

impl ScriptError {
    /// `true` when the error is a resource or control-flow problem rather than
    /// a bug in the script itself.
    pub fn is_control_flow(&self) -> bool {
        matches!(self, Self::Timeout | Self::Cancelled)
    }
}

impl fmt::Display for ScriptError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Runtime(message) => write!(formatter, "script error: {message}"),
            Self::Timeout => write!(formatter, "script exceeded its time limit"),
            Self::Cancelled => write!(formatter, "script was cancelled"),
            Self::OutOfMemory => write!(formatter, "script exhausted its memory limit"),
        }
    }
}

impl std::error::Error for ScriptError {}

#[cfg(test)]
mod tests {
    use super::ScopeSnapshot;

    #[test]
    fn json_round_trip_preserves_every_layer() {
        let mut snapshot = ScopeSnapshot::new();
        snapshot.local.insert("a".into(), "1".into());
        snapshot.data.insert("b".into(), "2".into());
        snapshot.environment.insert("c".into(), "3".into());
        snapshot.collection.insert("d".into(), "4".into());
        snapshot.globals.insert("e".into(), "5".into());

        assert_eq!(ScopeSnapshot::from_json(&snapshot.to_json()), snapshot);
    }

    #[test]
    fn from_json_tolerates_garbage() {
        let parsed = ScopeSnapshot::from_json(&serde_json::json!({
            "environment": { "k": "v" },
            "unknown": { "ignored": "yes" },
            "local": 7,
        }));

        assert_eq!(parsed.environment.get("k").map(String::as_str), Some("v"));
        assert!(parsed.local.is_empty());
    }
}
