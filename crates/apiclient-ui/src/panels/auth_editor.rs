//! Wiring for the auth editor.
//!
//! Three scopes share one editor: the request, its folder, and its collection.
//! The scope switch lives in the view; this module decides which scope an edit
//! lands in and keeps the view's fields in sync with whatever is stored there.
//!
//! Two rules shape it:
//!
//! 1. **A credential never leaves the model in plaintext.** The editor collects
//!    it, [`crate::auth_rows::auth_from_row`] writes it to the credential store
//!    and converts it to a reference, and the model stores the reference.
//! 2. **A failed store is reported, not hidden.** The edit still applies for the
//!    session; the editor shows a warning so the user knows why the next launch
//!    forgot it.

use std::cell::RefCell;
use std::rc::Rc;

use apiclient_core::model::{Auth, AuthLocation, SecretRef};
use apiclient_core::storage::{AuthScope, SecretBackend, auth_secret_key};
use slint::ComponentHandle;
use uuid::Uuid;

use crate::auth_rows::{self, AUTH_KINDS, AuthRow};
use crate::state::AppState;
use crate::ui::MainWindow;

/// Where an edit lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Request,
    Folder,
    Collection,
}

impl Scope {
    /// The view's `auth-scope` index.
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Folder,
            2 => Self::Collection,
            _ => Self::Request,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Request => 0,
            Self::Folder => 1,
            Self::Collection => 2,
        }
    }

    fn secret_scope(self) -> AuthScope {
        match self {
            Self::Request => AuthScope::Request,
            Self::Folder => AuthScope::Folder,
            Self::Collection => AuthScope::Collection,
        }
    }
}

/// The credential-store handle the editor writes through.
///
/// A boxed backend rather than a `SecretStore` so tests can inject a memory
/// implementation; production passes the real store.
pub type Backend = Rc<dyn SecretBackend>;

/// Repaints the editor for the scope the view currently shows.
pub fn refresh(window: &MainWindow, app: &AppState, backend: &Backend) {
    let _ = backend;
    let scope = Scope::from_index(window.get_auth_scope());
    let (collection, request) = (
        window.get_selected_collection() as usize,
        window.get_selected_request(),
    );

    let (auth, available) = match scope {
        Scope::Request => {
            if request < 0 {
                (None, false)
            } else {
                (
                    app.request(collection, request as usize)
                        .and_then(|r| r.auth.clone()),
                    true,
                )
            }
        }
        Scope::Folder => match folder_id_for(app, window, collection, request) {
            Some(id) => (folder_auth(app, collection, id), true),
            None => (None, false),
        },
        Scope::Collection => (
            app.collections.get(collection).and_then(|c| c.auth.clone()),
            true,
        ),
    };

    let row = auth_rows::row_from_auth(auth.as_ref(), 0);
    // A scope holding nothing of its own is not "unauthenticated" — it is
    // inheriting, and the editor says so rather than showing 无.
    let inheriting = available && row.kind == auth_rows::KIND_NONE;
    window.set_auth_inheriting(inheriting && scope != Scope::Request);
    window.set_auth_kind(row.kind);
    window.set_auth_username(row.username.as_str().into());
    window.set_auth_key_name(row.key_name.as_str().into());
    window.set_auth_key_location(row.key_location);
    // The credential field is deliberately blank: the plaintext is not read
    // back out of the store into the view.
    window.set_auth_token("".into());
}

/// The folder the current request sits in, if the scope selector points there.
fn folder_id_for(
    app: &AppState,
    window: &MainWindow,
    collection: usize,
    request: i32,
) -> Option<Uuid> {
    if request < 0 {
        return None;
    }
    let _ = window;
    app.folder_chain_for(collection, request as usize)
        .last()
        .copied()
}

/// The stored auth of `folder_id`, if the folder still exists.
fn folder_auth(app: &AppState, collection: usize, folder_id: Uuid) -> Option<Auth> {
    fn walk(items: &[apiclient_core::model::CollectionItem], id: Uuid) -> Option<Auth> {
        for item in items {
            match item {
                apiclient_core::model::CollectionItem::Folder(folder) => {
                    if folder.id == id {
                        return Some(folder.auth.clone().unwrap_or(Auth::None));
                    }
                    if let Some(found) = walk(&folder.items, id) {
                        return Some(found);
                    }
                }
                apiclient_core::model::CollectionItem::Request(_) => {}
            }
        }
        None
    }
    let collection = app.collections.get(collection)?;
    walk(&collection.items, folder_id)
}

/// The reference a secret for `scope` and `owner` lives under.
fn reference_for(scope: Scope, owner: Uuid, kind: &str) -> String {
    auth_secret_key(scope.secret_scope(), owner, kind)
}

/// The token field is intentionally blank after switching scenes. A change to
/// the username, key name or location alone must preserve the stored secret.
fn metadata_edit(previous: Option<Auth>, row: &AuthRow) -> Option<Auth> {
    if !row.credential.is_empty() {
        return None;
    }
    match previous? {
        Auth::Basic { username, password }
            if row.kind == auth_rows::KIND_BASIC && row.username != username =>
        {
            Some(Auth::Basic {
                username: row.username.clone(),
                password,
            })
        }
        Auth::ApiKey {
            key,
            value,
            location,
        } if row.kind == auth_rows::KIND_API_KEY => {
            let next = if row.key_location == 1 {
                AuthLocation::Query
            } else {
                AuthLocation::Header
            };
            (key != row.key_name || location != next).then(|| Auth::ApiKey {
                key: row.key_name.clone(),
                value,
                location: next,
            })
        }
        _ => None,
    }
}

/// Applies one edit to the scope the view shows.
pub fn apply_edit(
    window: &MainWindow,
    app: &Rc<RefCell<AppState>>,
    backend: &Backend,
    row: &AuthRow,
) {
    let scope = Scope::from_index(window.get_auth_scope());
    let collection = window.get_selected_collection() as usize;
    let request = window.get_selected_request();

    // The owner id names the credential: a request's own id, its folder's, or
    // the collection's. Two scopes can never collide.
    let (owner, previous) = match scope {
        Scope::Request => {
            if request < 0 {
                return;
            }
            let borrowed = app.borrow();
            let Some(stored) = borrowed.request(collection, request as usize) else {
                return;
            };
            let id = stored.id;
            drop(borrowed);
            (id, stored.auth)
        }
        Scope::Folder => {
            let borrowed = app.borrow();
            let Some(id) = folder_id_for(&borrowed, window, collection, request) else {
                return;
            };
            (id, folder_auth(&borrowed, collection, id))
        }
        Scope::Collection => {
            let borrowed = app.borrow();
            let Some(stored) = borrowed.collections.get(collection) else {
                return;
            };
            (stored.id, stored.auth.clone())
        }
    };

    let mut app = app.borrow_mut();
    let stored = if let Some(auth) = metadata_edit(previous, row) {
        Some(auth)
    } else {
        let kind = kind_word(row.kind);
        let mut reference = reference_for(scope, owner, kind);
        if scope == Scope::Request && app.scenarios.is_some() && kind != "none" {
            reference = app.draft_auth_reference(collection, request as usize, &reference);
        }
        let applied = auth_rows::auth_from_row(row, &reference, backend.as_ref());
        window.set_auth_store_warning(applied.warning().as_str().into());
        if kind != "none" {
            app.auth_values.insert(reference, row.credential.clone());
        }
        Some(applied.auth)
    };

    let outcome = match scope {
        Scope::Request => {
            if request < 0 {
                return;
            }
            app.update_request(collection, request as usize, |stored_request| {
                stored_request.auth = stored;
            })
        }
        Scope::Folder => {
            let Some(id) = folder_id_for(&app, window, collection, request) else {
                return;
            };
            app.update_folder_auth(collection, id, stored)
        }
        Scope::Collection => app.update_collection_auth(collection, stored),
    };
    if let Err(error) = outcome {
        window.set_auth_store_warning(error.as_str().into());
    }
}

/// The word a credential key carries for one kind.
fn kind_word(kind: i32) -> &'static str {
    match kind {
        auth_rows::KIND_BASIC => "basic",
        auth_rows::KIND_BEARER => "bearer",
        auth_rows::KIND_API_KEY => "apikey",
        _ => "none",
    }
}

/// Connects the auth editor's callbacks.
pub fn connect(window: &MainWindow, app: &Rc<RefCell<AppState>>, backend: Backend) {
    {
        let weak = window.as_weak();
        let app = app.clone();
        let backend = backend.clone();
        window.on_auth_scope_changed(move |index| {
            let Some(window) = weak.upgrade() else { return };
            // The view only emits the callback; the Rust side owns the
            // `auth-scope` property, so write it before repainting or the
            // editor would reload the previous scope's values.
            window.set_auth_scope(index);
            refresh(&window, &app.borrow(), &backend);
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let backend = backend.clone();
        window.on_auth_kind_changed(move |kind| {
            let Some(window) = weak.upgrade() else { return };
            let mut row = row_from_view(&window, kind);
            row.credential.clear();
            window.set_auth_kind(kind);
            apply_edit(&window, &app, &backend, &row);
            refresh(&window, &app.borrow(), &backend);
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let backend = backend.clone();
        window.on_auth_credential_edited(move |name, secret| {
            let Some(window) = weak.upgrade() else { return };
            let mut row = row_from_view(&window, window.get_auth_kind());
            // The two text fields report through one callback: which one is
            // the name depends on the kind.
            match row.kind {
                auth_rows::KIND_BASIC => row.username = name.to_string(),
                auth_rows::KIND_API_KEY => row.key_name = name.to_string(),
                _ => {}
            }
            row.credential = secret.to_string();
            apply_edit(&window, &app, &backend, &row);
            // The view already holds the typed value. Repainting here blanks
            // the credential after every keystroke. Scope and request changes
            // still clear the field via refresh().
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let backend = backend.clone();
        window.on_auth_key_location_changed(move |location| {
            let Some(window) = weak.upgrade() else { return };
            window.set_auth_key_location(location);
            let row = row_from_view(&window, window.get_auth_kind());
            apply_edit(&window, &app, &backend, &row);
            refresh(&window, &app.borrow(), &backend);
        });
    }
}

/// Reads the editor's current fields into one row.
fn row_from_view(window: &MainWindow, kind: i32) -> AuthRow {
    AuthRow {
        kind,
        username: window.get_auth_username().to_string(),
        credential: window.get_auth_token().to_string(),
        key_name: window.get_auth_key_name().to_string(),
        key_location: window.get_auth_key_location(),
    }
}

/// The kinds list the view shows, for callers that need to assert on it.
pub fn kinds() -> Vec<&'static str> {
    AUTH_KINDS.to_vec()
}

/// A reference with no secret behind it, for a scope that has none.
pub fn empty_reference() -> SecretRef {
    SecretRef::new("")
}

#[cfg(test)]
mod tests {
    use super::*;
    use apiclient_core::storage::SecretError;
    use std::collections::HashMap;

    #[test]
    fn changing_an_api_key_location_after_scene_switch_preserves_the_credential() {
        let previous = Auth::ApiKey {
            key: "X-Key".into(),
            location: AuthLocation::Header,
            value: SecretRef::new("stored-token"),
        };
        let mut row = auth_rows::row_from_auth(Some(&previous), 0);
        row.key_location = 1;
        assert!(matches!(
            metadata_edit(Some(previous.clone()),&row),
            Some(Auth::ApiKey { location:AuthLocation::Query, value, .. }) if value.as_str() == "stored-token"
        ));
        row.credential = "replacement".into();
        assert!(metadata_edit(Some(previous), &row).is_none());
    }

    #[derive(Default)]
    struct MemoryBackend {
        values: RefCell<HashMap<String, String>>,
    }

    impl SecretBackend for MemoryBackend {
        fn set(&self, key: &str, value: &str) -> Result<(), SecretError> {
            self.values
                .borrow_mut()
                .insert(key.to_string(), value.to_string());
            Ok(())
        }
    }

    #[test]
    fn the_scope_index_round_trips() {
        for scope in [Scope::Request, Scope::Folder, Scope::Collection] {
            assert_eq!(Scope::from_index(scope.to_index()), scope);
        }
    }

    #[test]
    fn an_out_of_range_index_falls_back_to_the_request_scope() {
        assert_eq!(Scope::from_index(99), Scope::Request);
        assert_eq!(Scope::from_index(-1), Scope::Request);
    }

    #[test]
    fn two_scopes_never_share_a_credential_reference() {
        let owner = Uuid::nil();
        assert_ne!(
            reference_for(Scope::Request, owner, "bearer"),
            reference_for(Scope::Collection, owner, "bearer")
        );
    }

    #[test]
    fn the_kind_word_names_the_stored_kind() {
        assert_eq!(kind_word(auth_rows::KIND_BEARER), "bearer");
        assert_eq!(kind_word(auth_rows::KIND_API_KEY), "apikey");
        assert_eq!(kind_word(auth_rows::KIND_NONE), "none");
    }

    #[test]
    fn a_memory_backend_receives_the_plaintext() {
        let backend = MemoryBackend::default();
        let row = AuthRow {
            kind: auth_rows::KIND_BEARER,
            credential: "tok".into(),
            ..AuthRow::default()
        };
        auth_rows::auth_from_row(&row, "k", &backend);
        assert_eq!(backend.values.borrow().get("k"), Some(&"tok".to_string()));
    }
}
