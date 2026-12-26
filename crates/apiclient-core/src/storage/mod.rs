//! Workspace persistence: crash-safe writes, schema-aware loads, drafts and
//! per-path write coalescing.
//!
//! Everything that reaches the disk goes through [`atomic::write_atomically`] or
//! its draft-aware sibling [`atomic::write_with_draft`], so no other module
//! needs to know how a save survives a crash. Loading goes through
//! [`Workspace::load_json`], which is the only path that applies the schema
//! upgrade chain, so no caller can accidentally skip version handling.

pub mod atomic;
pub mod auth_secret;
pub mod clock;
pub mod history_store;
pub mod protected;
pub mod secrets;
pub mod single_instance;
pub mod transfer;
pub mod workspace;

pub use atomic::{
    DRAFT_SUFFIX, commit_draft, draft_path, replace_file, stage_draft, write_atomically,
    write_with_draft,
};
pub use auth_secret::{
    AuthScope, AuthSecretOutcome, SecretBackend, auth_secret_key, store_auth_secret,
};
pub use clock::{civil_from_days, now_ms, utc_date};
pub use history_store::{
    HistoryDay, append as append_history, day_files, day_path, load_all as load_history,
    load_recent as load_recent_history, prune_files as prune_history_files,
};
pub use secrets::{SecretError, SecretStore};
pub use single_instance::{LockError, WorkspaceLock};
pub use transfer::{
    ImportError, ImportReport, export_collection, export_postman_collection,
    export_postman_environment, import_collection, import_collection_with_report,
    import_postman_environment, is_postman_environment,
};
pub use workspace::{Debouncer, Workspace, WorkspaceError};

/// The coalescing window for editor-driven saves (`500 ms`).
///
/// Long enough that a burst of keystrokes costs one write, short enough that a
/// crash loses at most half a second of typing on top of the drafts.
pub const SAVE_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(500);
