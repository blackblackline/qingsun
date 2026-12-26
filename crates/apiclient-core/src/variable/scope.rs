//! Five-layer variable scope stack.
//!
//! Lookup precedence is `Local > Data > Environment > Collection > Globals`.
//! Every layer is an independent `BTreeMap`, so a key may be present in more
//! than one layer at once; removing the winner reveals the next one.

use std::collections::BTreeMap;

/// One of the five variable layers, ordered from highest to lowest precedence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Per-request script variables; the highest precedence layer.
    Local,
    /// Values captured from responses (legacy `data` layer).
    Data,
    /// A selected environment.
    Environment,
    /// Variables attached to the collection.
    Collection,
    /// Global variables; the lowest precedence layer.
    Globals,
}

impl Scope {
    /// All layers in lookup order, highest precedence first.
    pub const ALL: [Scope; 5] = [
        Scope::Local,
        Scope::Data,
        Scope::Environment,
        Scope::Collection,
        Scope::Globals,
    ];
}

/// A stack of the five variable layers.
#[derive(Clone, Debug, Default)]
pub struct ScopeStack {
    // Names and opaque references only. Credentials are fetched by the
    // transport, never copied to script snapshots or restored from scripts.
    environment_secrets: BTreeMap<String, String>,
    local: BTreeMap<String, String>,
    data: BTreeMap<String, String>,
    environment: BTreeMap<String, String>,
    collection: BTreeMap<String, String>,
    globals: BTreeMap<String, String>,
}

impl ScopeStack {
    /// Creates an empty stack.
    pub fn new() -> Self {
        Self::default()
    }

    /// Remember a dedicated secret even when its backing file is unavailable.
    pub fn declare_environment_secret(&mut self, key: &str, reference: String) {
        self.environment_secrets.insert(key.to_owned(), reference);
    }

    /// Ordinary placeholders have no protected reference.
    pub fn environment_secret(&self, key: &str) -> Option<&str> {
        self.environment_secrets.get(key).map(String::as_str)
    }

    /// Resolves `key` through every layer, honouring the precedence order.
    pub fn get(&self, key: &str) -> Option<&str> {
        for scope in Scope::ALL {
            if let Some(value) = self.layer(scope).get(key) {
                return Some(value.as_str());
            }
        }
        None
    }

    /// Reports which layer currently wins for `key`, for diagnostics.
    pub fn scope_of(&self, key: &str) -> Option<Scope> {
        Scope::ALL
            .iter()
            .copied()
            .find(|scope| self.layer(*scope).contains_key(key))
    }

    /// Inserts or overwrites `key` in one layer only.
    pub fn set(&mut self, scope: Scope, key: impl Into<String>, value: impl Into<String>) {
        self.layer_mut(scope).insert(key.into(), value.into());
    }

    /// Removes `key` from one layer, returning the value it held there.
    pub fn unset(&mut self, scope: Scope, key: &str) -> Option<String> {
        self.layer_mut(scope).remove(key)
    }

    /// Drops every key in one layer.
    pub fn clear(&mut self, scope: Scope) {
        self.layer_mut(scope).clear();
    }

    /// Copies every layer into a [`ScopeSnapshot`] for script input.
    ///
    /// Each layer maps onto its snapshot counterpart by name, so a script
    /// reading `pm.environment.get("host")` sees exactly the value the
    /// interpolation pass would use — including shadowing, which the per-layer
    /// copy preserves naturally.
    pub fn snapshot(&self) -> crate::script::ScopeSnapshot {
        let mut out = crate::script::ScopeSnapshot::new();
        for scope in Scope::ALL {
            let source = self.layer(scope);
            *out.layer_mut(scope) = source.clone();
        }
        out
    }

    /// Replaces the contents of one layer from a snapshot's layer.
    ///
    /// Used to write a script's variable edits back onto the run's stack: the
    /// snapshot is the full post-script layer state, so the replace (not a
    /// merge) is the honest write-back — a key the script removed from its
    /// mirror must disappear from the run's stack too.
    pub fn restore_layer(&mut self, scope: Scope, snapshot: &crate::script::ScopeSnapshot) {
        let replacement = snapshot.layer(scope).clone();
        *self.layer_mut(scope) = replacement;
    }

    fn layer(&self, scope: Scope) -> &BTreeMap<String, String> {
        match scope {
            Scope::Local => &self.local,
            Scope::Data => &self.data,
            Scope::Environment => &self.environment,
            Scope::Collection => &self.collection,
            Scope::Globals => &self.globals,
        }
    }

    fn layer_mut(&mut self, scope: Scope) -> &mut BTreeMap<String, String> {
        match scope {
            Scope::Local => &mut self.local,
            Scope::Data => &mut self.data,
            Scope::Environment => &mut self.environment,
            Scope::Collection => &mut self.collection,
            Scope::Globals => &mut self.globals,
        }
    }
}
