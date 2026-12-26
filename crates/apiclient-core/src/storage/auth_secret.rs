//! Writing auth secrets to the credential store without losing the user's edit.
//!
//! An auth editor collects a token and the model stores only a *reference* to
//! it (`SecretRef`), with the plaintext living in the platform credential
//! store. That split is the whole reason no secret reaches the workspace JSON.
//!
//! It also means the write can fail — a locked store, a denied operation, a CI
//! machine with no credential service at all. This module owns the rule for
//! that case: **a failed write still produces a reference.** The reference is
//! what the model stores, so refusing to produce one would discard the user's
//! edit entirely; instead the caller gets `stored: false` and can tell them the
//! credential lasts only for this session.
//!
//! [`SecretBackend`] exists so that failure is testable. `SecretStore` wraps the
//! real keyring, which cannot be made to fail on demand; a memory backend can.

use uuid::Uuid;

use crate::model::SecretRef;
use crate::storage::secrets::SecretError;

/// Which scope owns a secret. Part of the key so two scopes cannot collide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthScope {
    Collection,
    Folder,
    Request,
}

impl AuthScope {
    /// The lowercase word used in a credential key.
    pub fn as_key_part(self) -> &'static str {
        match self {
            Self::Collection => "collection",
            Self::Folder => "folder",
            Self::Request => "request",
        }
    }
}

/// The minimal credential-store surface this module needs.
///
/// `SecretStore` implements it in production; tests implement it with a map
/// and a failure switch.
pub trait SecretBackend {
    fn set(&self, key: &str, value: &str) -> Result<(), SecretError>;
}

impl SecretBackend for crate::storage::secrets::SecretStore {
    fn set(&self, key: &str, value: &str) -> Result<(), SecretError> {
        crate::storage::secrets::SecretStore::set(self, key, value)
    }
}

/// The result of trying to store one auth secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthSecretOutcome {
    /// What the model must store. Always produced, stored or not.
    pub reference: SecretRef,
    /// Whether the plaintext actually reached the credential store.
    pub stored: bool,
}

/// Builds the credential key for one scope's auth secret.
///
/// The shape is `<scope>-<id>-<kind>`, e.g. `request-<uuid>-bearer`. It is
/// stable across launches, because a changing key would orphan the stored
/// secret while the model still held the old reference.
pub fn auth_secret_key(scope: AuthScope, id: Uuid, kind: &str) -> String {
    format!("{}-{}-{}", scope.as_key_part(), id, kind)
}

/// Stores `value` and returns the reference the model should hold.
///
/// A failed write is not an `Err`: the reference is still returned with
/// `stored: false`, because the caller's next step is storing that reference in
/// the model — and dropping the user's input to report a store failure would be
/// the worse outcome.
pub fn store_auth_secret(
    backend: &dyn SecretBackend,
    scope_key: &str,
    value: &str,
) -> AuthSecretOutcome {
    let stored = backend.set(scope_key, value).is_ok();
    AuthSecretOutcome {
        reference: SecretRef::new(scope_key),
        stored,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    /// A credential store that can be told to fail, which the real keyring
    /// cannot be.
    #[derive(Default)]
    struct MemoryBackend {
        values: RefCell<HashMap<String, String>>,
        fail: Cell<bool>,
    }

    impl MemoryBackend {
        fn failing() -> Self {
            let backend = Self::default();
            backend.fail.set(true);
            backend
        }
    }

    impl SecretBackend for MemoryBackend {
        fn set(&self, key: &str, value: &str) -> Result<(), SecretError> {
            if self.fail.get() {
                return Err(SecretError::Keyring("locked".to_string()));
            }
            self.values
                .borrow_mut()
                .insert(key.to_string(), value.to_string());
            Ok(())
        }
    }

    #[test]
    fn a_successful_write_reports_stored() {
        let backend = MemoryBackend::default();
        let outcome = store_auth_secret(&backend, "collection-abc-bearer", "tok");

        assert!(outcome.stored);
        assert_eq!(outcome.reference.as_str(), "collection-abc-bearer");
        assert_eq!(
            backend.values.borrow().get("collection-abc-bearer"),
            Some(&"tok".to_string()),
            "the plaintext must actually reach the store"
        );
    }

    #[test]
    fn a_failed_write_still_returns_a_reference() {
        let backend = MemoryBackend::failing();
        let outcome = store_auth_secret(&backend, "request-1-bearer", "tok");

        // The model stores the reference, so producing none would discard the
        // user's edit entirely.
        assert!(!outcome.stored);
        assert_eq!(outcome.reference.as_str(), "request-1-bearer");
    }

    #[test]
    fn the_generated_key_names_the_scope_and_the_owner() {
        assert_eq!(
            auth_secret_key(AuthScope::Request, Uuid::nil(), "bearer"),
            "request-00000000-0000-0000-0000-000000000000-bearer"
        );
        assert_eq!(
            auth_secret_key(AuthScope::Collection, Uuid::nil(), "apikey"),
            "collection-00000000-0000-0000-0000-000000000000-apikey"
        );
    }

    #[test]
    fn two_scopes_never_share_a_key() {
        let id = Uuid::nil();
        assert_ne!(
            auth_secret_key(AuthScope::Request, id, "bearer"),
            auth_secret_key(AuthScope::Collection, id, "bearer"),
            "the same id under different scopes must not collide"
        );
    }
}
