//! Domain model shared by every Qingsun layer.
//!
//! This module is pure data plus serde: it defines the shapes that storage
//! reads and writes, that HTTP fills in, and that the GUI renders. No I/O,
//! networking, script execution or assertion evaluation lives here.

pub mod assertion;
pub mod auth_resolve;
pub mod collection;
pub mod environment;
pub mod history;
pub mod request;
pub mod response;
pub mod schema;
pub mod settings;
pub mod tree;

pub use assertion::{Assertion, AssertionOperator, AssertionTarget, TypedValue};
pub use auth_resolve::resolve_auth;
pub use collection::{Collection, CollectionItem, Folder};
pub use environment::Environment;
pub use history::{HistoryEntry, MAX_AGE_MS, MAX_ENTRIES, is_expired, prune};
pub use request::{
    Auth, AuthLocation, Body, BodyMode, EXAMPLE_BODY_LIMIT, KeyValue, MultipartPart, Request,
    ResponseExample, SecretRef,
};
pub use response::{Response, ScriptPhase, TestResult, TestSource};
pub use schema::{
    CURRENT_SCHEMA_VERSION, SCHEMA_VERSION_FIELD, SchemaError, SchemaVersioned, migrate,
    migrate_to_current, read_schema_version,
};
pub use settings::{ScriptSnippet, Settings, ThemeMode};
pub use tree::{TreeEntry, TreeKind, all_folders, all_requests, flatten, folder_chain_for};
