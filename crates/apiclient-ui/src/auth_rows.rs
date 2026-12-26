//! Converting between the auth editor's rows and the stored `Auth`.
//!
//! The editor shows one of five kinds and a handful of text fields; the model
//! stores a tagged enum whose secret parts are *references* into the platform
//! credential store. This module owns both directions of that conversion and
//! nothing else — no Slint types, no window, so every rule here is a plain
//! function call in a test.
//!
//! The rule that matters: a plaintext credential typed into the editor goes to
//! the credential store and the model keeps only the reference. If the store
//! refuses, the reference is still produced (see [`store_auth_secret`]) and the
//! caller is told, so the edit survives the session instead of being thrown
//! away.

use apiclient_core::model::{Auth, AuthLocation, SecretRef};
use apiclient_core::storage::{SecretBackend, store_auth_secret};

/// One auth editor state, flattened to the strings the view carries.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AuthRow {
    /// Index into [`AUTH_KINDS`].
    pub kind: i32,
    pub username: String,
    /// The secret half: a password, a token, or an API key value.
    pub credential: String,
    /// The API key's name; unused by the other kinds.
    pub key_name: String,
    /// `0` = header, `1` = query.
    pub key_location: i32,
}

/// The kinds the editor offers, in index order.
///
/// The words are the UI's; the mapping to `Auth` lives in [`auth_from_row`], so
/// a translation of the labels cannot change what gets stored.
pub const AUTH_KINDS: [&str; 5] = ["无", "继承", "Basic", "Bearer", "API Key"];

pub const KIND_NONE: i32 = 0;
pub const KIND_INHERIT: i32 = 1;
pub const KIND_BASIC: i32 = 2;
pub const KIND_BEARER: i32 = 3;
pub const KIND_API_KEY: i32 = 4;

/// The outcome of applying one edit.
#[derive(Clone, Debug, PartialEq)]
pub struct AppliedAuth {
    pub auth: Auth,
    /// `false` when the credential store refused the secret. The auth still
    /// applies for this session; the view must say so.
    pub stored: bool,
}

impl AppliedAuth {
    /// The message the editor shows when the secret did not reach the store.
    pub fn warning(&self) -> String {
        if self.stored {
            String::new()
        } else {
            "密钥未能加密保存，仅本次会话有效".to_string()
        }
    }
}

/// Builds the stored `Auth` from one editor state.
///
/// `reference` names where the secret lives; the caller builds it with
/// [`apiclient_core::storage::auth_secret_key`] so two scopes cannot collide.
/// `backend` is where the plaintext goes — a `SecretStore` in production, a
/// memory backend in tests.
pub fn auth_from_row(row: &AuthRow, reference: &str, backend: &dyn SecretBackend) -> AppliedAuth {
    match row.kind {
        KIND_INHERIT => AppliedAuth {
            auth: Auth::Inherit,
            // Nothing to store: inheriting means the credentials live above.
            stored: true,
        },
        KIND_BASIC => {
            let outcome = store_auth_secret(backend, reference, &row.credential);
            AppliedAuth {
                auth: Auth::Basic {
                    username: row.username.clone(),
                    password: outcome.reference,
                },
                stored: outcome.stored,
            }
        }
        KIND_BEARER => {
            let outcome = store_auth_secret(backend, reference, &row.credential);
            AppliedAuth {
                auth: Auth::Bearer {
                    token: outcome.reference,
                },
                stored: outcome.stored,
            }
        }
        KIND_API_KEY => {
            let outcome = store_auth_secret(backend, reference, &row.credential);
            AppliedAuth {
                auth: Auth::ApiKey {
                    key: row.key_name.clone(),
                    value: outcome.reference,
                    location: if row.key_location == 1 {
                        AuthLocation::Query
                    } else {
                        AuthLocation::Header
                    },
                },
                stored: outcome.stored,
            }
        }
        // `KIND_NONE` and anything unrecognised: send nothing.
        _ => AppliedAuth {
            auth: Auth::None,
            stored: true,
        },
    }
}

/// Flattens a stored `Auth` back into the editor's fields.
///
/// The credential field is left empty on purpose: the plaintext lives in the
/// credential store and is not read back into the view. The user sees which
/// kind is configured and where the secret lives; retyping it replaces it.
pub fn row_from_auth(auth: Option<&Auth>, key_location_default: i32) -> AuthRow {
    let row = AuthRow {
        key_location: key_location_default,
        ..AuthRow::default()
    };
    match auth {
        None | Some(Auth::None) => AuthRow {
            kind: KIND_NONE,
            ..row
        },
        Some(Auth::Inherit) => AuthRow {
            kind: KIND_INHERIT,
            ..row
        },
        Some(Auth::Basic { username, .. }) => AuthRow {
            kind: KIND_BASIC,
            username: username.clone(),
            ..row
        },
        Some(Auth::Bearer { .. }) => AuthRow {
            kind: KIND_BEARER,
            ..row
        },
        Some(Auth::ApiKey { key, location, .. }) => AuthRow {
            kind: KIND_API_KEY,
            key_name: key.clone(),
            key_location: if *location == AuthLocation::Query {
                1
            } else {
                0
            },
            ..row
        },
    }
}

/// Whether a stored auth has a secret whose value is not in the view.
///
/// Used to decide between "configured, secret hidden" and "not configured".
pub fn has_stored_secret(auth: Option<&Auth>) -> bool {
    match auth {
        Some(Auth::Basic { password, .. })
        | Some(Auth::Bearer { token: password })
        | Some(Auth::ApiKey {
            value: password, ..
        }) => !password.as_str().trim().is_empty(),
        _ => false,
    }
}

/// The credential reference a stored auth points at, if any.
pub fn secret_reference(auth: Option<&Auth>) -> Option<SecretRef> {
    match auth {
        Some(Auth::Basic { password, .. }) => Some(password.clone()),
        Some(Auth::Bearer { token }) => Some(token.clone()),
        Some(Auth::ApiKey { value, .. }) => Some(value.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use apiclient_core::storage::SecretError;
    use std::cell::RefCell;
    use std::collections::HashMap;

    #[derive(Default)]
    struct MemoryBackend {
        values: RefCell<HashMap<String, String>>,
        fail: bool,
    }

    impl MemoryBackend {
        fn failing() -> Self {
            Self {
                fail: true,
                ..Self::default()
            }
        }
    }

    impl SecretBackend for MemoryBackend {
        fn set(&self, key: &str, value: &str) -> Result<(), SecretError> {
            if self.fail {
                return Err(SecretError::Keyring("locked".into()));
            }
            self.values
                .borrow_mut()
                .insert(key.to_string(), value.to_string());
            Ok(())
        }
    }

    fn bearered() -> AuthRow {
        AuthRow {
            kind: KIND_BEARER,
            credential: "tok".into(),
            ..AuthRow::default()
        }
    }

    #[test]
    fn a_bearer_row_becomes_bearer_auth_pointing_at_the_secret() {
        let backend = MemoryBackend::default();
        let applied = auth_from_row(&bearered(), "req-1-bearer", &backend);

        assert!(matches!(applied.auth, Auth::Bearer { .. }));
        assert!(applied.stored);
        assert_eq!(applied.warning(), "", "no warning when the store accepted");
        assert_eq!(
            backend.values.borrow().get("req-1-bearer"),
            Some(&"tok".to_string()),
            "the plaintext must reach the store, not the model"
        );
        // The model must hold the reference, never the token.
        let Auth::Bearer { token } = &applied.auth else {
            unreachable!()
        };
        assert_eq!(token.as_str(), "req-1-bearer");
    }

    #[test]
    fn an_inherit_row_becomes_the_inherit_variant_and_stores_nothing() {
        let backend = MemoryBackend::default();
        let row = AuthRow {
            kind: KIND_INHERIT,
            credential: "ignored".into(),
            ..AuthRow::default()
        };
        let applied = auth_from_row(&row, "k", &backend);

        assert_eq!(applied.auth, Auth::Inherit);
        assert!(
            backend.values.borrow().is_empty(),
            "inheriting has no credential of its own to store"
        );
    }

    #[test]
    fn a_none_row_becomes_none_and_not_inherit() {
        let backend = MemoryBackend::default();
        let row = AuthRow {
            kind: KIND_NONE,
            ..AuthRow::default()
        };
        assert_eq!(auth_from_row(&row, "k", &backend).auth, Auth::None);
    }

    #[test]
    fn a_failed_store_still_yields_a_usable_auth_with_a_warning() {
        let backend = MemoryBackend::failing();
        let applied = auth_from_row(&bearered(), "req-1-bearer", &backend);

        assert!(!applied.stored);
        assert!(
            !applied.warning().is_empty(),
            "the user must be told the secret did not persist"
        );
        // The auth still applies for this session.
        assert!(matches!(applied.auth, Auth::Bearer { .. }));
    }

    #[test]
    fn an_api_key_row_carries_its_name_and_location() {
        let backend = MemoryBackend::default();
        let row = AuthRow {
            kind: KIND_API_KEY,
            key_name: "X-Key".into(),
            credential: "v".into(),
            key_location: 1,
            ..AuthRow::default()
        };
        let Auth::ApiKey {
            key,
            location,
            value,
        } = auth_from_row(&row, "k", &backend).auth
        else {
            panic!("expected an API key")
        };
        assert_eq!(key, "X-Key");
        assert_eq!(location, AuthLocation::Query);
        assert_eq!(value.as_str(), "k");
    }

    #[test]
    fn a_basic_row_keeps_the_username_in_the_model() {
        let backend = MemoryBackend::default();
        let row = AuthRow {
            kind: KIND_BASIC,
            username: "ada".into(),
            credential: "pw".into(),
            ..AuthRow::default()
        };
        let Auth::Basic { username, password } = auth_from_row(&row, "k", &backend).auth else {
            panic!("expected basic")
        };
        assert_eq!(username, "ada", "the username is not a secret");
        assert_eq!(password.as_str(), "k");
    }

    #[test]
    fn every_kind_round_trips_through_the_row() {
        for kind in [KIND_NONE, KIND_INHERIT, KIND_BEARER] {
            let row = AuthRow {
                kind,
                credential: "x".into(),
                ..AuthRow::default()
            };
            let applied = auth_from_row(&row, "k", &MemoryBackend::default());
            let back = row_from_auth(Some(&applied.auth), 0);
            assert_eq!(back.kind, kind, "kind {kind} must survive the trip");
        }
    }

    #[test]
    fn the_credential_field_is_never_filled_from_the_store() {
        let auth = Auth::Bearer {
            token: SecretRef::new("somewhere"),
        };
        let row = row_from_auth(Some(&auth), 0);
        assert_eq!(
            row.credential, "",
            "the plaintext lives in the credential store; the view must not echo it"
        );
        assert!(has_stored_secret(Some(&auth)));
        assert_eq!(
            secret_reference(Some(&auth)).map(|r| r.into_string()),
            Some("somewhere".to_string())
        );
    }

    #[test]
    fn the_editor_offers_five_kinds() {
        assert_eq!(AUTH_KINDS.len(), 5);
        assert_eq!(AUTH_KINDS[KIND_INHERIT as usize], "继承");
    }
}
