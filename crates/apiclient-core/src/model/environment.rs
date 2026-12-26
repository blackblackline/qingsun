//! Environment model and its three-state variables.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::request::{KeyValue, SecretRef};

/// A named environment.
///
/// Every variable has an initial value, a current value and a secret flag
/// (design §4.2). `secret` rows have their plaintext in the credential store;
/// those rows keep the flag but not the value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Environment {
    pub id: Uuid,
    pub name: String,
    /// Colour dot shown in the environment switcher.
    #[serde(default)]
    pub color: String,
    /// Initial values; restoring `current` resets to these.
    #[serde(default)]
    pub initial: Vec<KeyValue>,
    /// Current values, writable by scripts.
    #[serde(default)]
    pub current: Vec<KeyValue>,
    /// Rows whose plaintext lives in the credential store.
    #[serde(default)]
    pub secret: Vec<KeyValue>,
}

impl Environment {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            color: String::new(),
            initial: Vec::new(),
            current: Vec::new(),
            secret: Vec::new(),
        }
    }

    /// Rows that must be stored in, and read from, the credential store.
    pub fn secret_rows(&self) -> impl Iterator<Item = &KeyValue> {
        self.secret
            .iter()
            .chain(self.initial.iter().filter(|row| row.secret))
            .chain(self.current.iter().filter(|row| row.secret))
    }

    /// Logical credential references for every sensitive variable.
    ///
    /// References are namespaced by environment id so that two environments can
    /// hold a `token` each without colliding in the credential store.
    pub fn secret_refs(&self) -> Vec<SecretRef> {
        self.secret_rows()
            .map(|row| SecretRef::new(format!("env:{}/{}", self.id, row.key)))
            .collect()
    }
}
