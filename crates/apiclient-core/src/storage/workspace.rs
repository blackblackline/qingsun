//! The workspace root and its JSON documents.
//!
//! A workspace is one directory: collections, environments, globals and
//! settings as JSON files plus their drafts. This module is the only place that
//! turns a model into bytes on disk, so the schema rules and the crash-safety
//! rules are enforced once instead of once per caller.
//!
//! # The two guarantees
//!
//! * **No half-written file.** A document on disk is always a complete document:
//!   writes are staged and then replaced atomically (see [`super::atomic`]).
//! * **No silent downgrade.** Loading goes through the schema chain. A file
//!   written by a newer build is reported as [`WorkspaceError::NewerSchema`] and
//!   is never rewritten, because writing it back would drop the fields this
//!   build does not model.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::model::schema::{
    CURRENT_SCHEMA_VERSION, SCHEMA_VERSION_FIELD, SchemaError, migrate_to_current,
    read_schema_version,
};
use crate::storage::atomic::{DRAFT_SUFFIX, write_with_draft};

/// Why a workspace document could not be read or written.
///
/// [`WorkspaceError::NewerSchema`] is separated from [`WorkspaceError::Schema`]
/// on purpose: the first means "this file is fine but belongs to a newer build",
/// which the caller turns into a read-only tab, while the second means the file
/// is broken and the caller should offer recovery.
#[derive(Debug)]
pub enum WorkspaceError {
    /// The document was written by a build ahead of this one.
    NewerSchema { found: u32, supported: u32 },
    /// The document is not valid JSON for this model, or lost a migration.
    Schema(SchemaError),
    /// The file could not be read, replaced or removed.
    Io(io::Error),
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // Delegated so the "open it read-only" guidance stays in one place.
            Self::NewerSchema { found, supported } => fmt::Display::fmt(
                &SchemaError::NewerThanSupported {
                    found: *found,
                    supported: *supported,
                },
                formatter,
            ),
            Self::Schema(error) => fmt::Display::fmt(error, formatter),
            Self::Io(error) => write!(formatter, "workspace I/O failed: {error}"),
        }
    }
}

impl std::error::Error for WorkspaceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Schema(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::NewerSchema { .. } => None,
        }
    }
}

impl From<SchemaError> for WorkspaceError {
    fn from(error: SchemaError) -> Self {
        match error {
            SchemaError::NewerThanSupported { found, supported } => {
                Self::NewerSchema { found, supported }
            }
            other => Self::Schema(other),
        }
    }
}

impl From<io::Error> for WorkspaceError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// An opened workspace directory.
#[derive(Clone, Debug)]
pub struct Workspace {
    root: PathBuf,
}

impl Workspace {
    /// Open (or create) the workspace rooted at `root`.
    ///
    /// The directory is created when missing: a first launch has no workspace
    /// yet, and failing to open one would be a startup error with no recovery
    /// path for the user.
    ///
    /// # Errors
    ///
    /// Returns the I/O error when the directory cannot be created or is not a
    /// directory.
    pub fn open(root: &Path) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        Ok(Self {
            root: root.to_path_buf(),
        })
    }

    /// The workspace root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolve `path` against the workspace root.
    ///
    /// Absolute paths are taken as given so callers can address workspace files
    /// and fixtures alike with one code path, while relative paths stay
    /// portable: a document that mentions `collections/x.json` keeps working
    /// when the workspace is moved.
    pub fn resolve(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        }
    }

    /// Serialise `value` and save it as a versioned document.
    ///
    /// A model with no `schemaVersion` field of its own (every model in this
    /// crate) gets the header stamped on the way out; a document that already
    /// declares one is validated first, so a newer document cannot be written
    /// back as a downgrade.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceError::NewerSchema`] when `value` declares a version
    /// ahead of this build — before anything is written, so the existing file
    /// is untouched — and [`WorkspaceError::Schema`] when `value` is not a JSON
    /// object or cannot be serialised.
    pub fn save_json<T: Serialize>(&self, path: &Path, value: &T) -> Result<(), WorkspaceError> {
        let document = encode_document(value)?;
        let mut bytes = serde_json::to_vec_pretty(&document).map_err(decode_error)?;
        // A trailing newline keeps the files diff-friendly for anyone who keeps
        // a workspace in version control.
        bytes.push(b'\n');

        write_with_draft(&self.resolve(path), &bytes)?;
        Ok(())
    }

    /// Load a versioned document and decode it into `T`.
    ///
    /// # Errors
    ///
    /// [`WorkspaceError::NewerSchema`] when the document is ahead of this build,
    /// [`WorkspaceError::Schema`] when it is not a readable versioned document
    /// or does not match `T`, and [`WorkspaceError::Io`] when it cannot be read.
    pub fn load_json<T: DeserializeOwned>(&self, path: &Path) -> Result<T, WorkspaceError> {
        let document = self.load_versioned_json(path)?;
        serde_json::from_value(document).map_err(decode_error)
    }

    /// Load a versioned document as generic JSON, after migrating it to the
    /// current schema.
    ///
    /// # Errors
    ///
    /// [`WorkspaceError::NewerSchema`] for a future document; the file is left
    /// exactly as it was found. [`WorkspaceError::Schema`] for invalid JSON or a
    /// document with no usable `schemaVersion`. [`WorkspaceError::Io`] when the
    /// file cannot be read.
    pub fn load_versioned_json(&self, path: &Path) -> Result<Value, WorkspaceError> {
        let bytes = fs::read(self.resolve(path))?;
        let document: Value = serde_json::from_slice(&bytes).map_err(decode_error)?;
        // `migrate_to_current` is what rejects a version from the future; it is
        // also the only place the upgrade chain is applied, so no loader can
        // skip it. This is a pure function over the in-memory document, so a
        // refusal cannot touch the file.
        let document = migrate_to_current(document)?;
        Ok(document)
    }

    /// Find every `.draft` file left in the workspace; sorted for determinism.
    ///
    /// A draft means a save was interrupted between staging and committing, so
    /// the draft holds the newest content and the target holds the previous
    /// version. The caller decides which to keep — this function only reports.
    ///
    /// # Errors
    ///
    /// Returns the I/O error for an unreadable subdirectory; a missing workspace
    /// root is an empty result, not an error, because that is a normal first run.
    pub fn recover_drafts(&self) -> io::Result<Vec<PathBuf>> {
        let mut drafts = BTreeSet::new();
        let mut pending = vec![self.root.clone()];

        while let Some(directory) = pending.pop() {
            let entries = match fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };

            for entry in entries {
                let entry = entry?;
                let path = entry.path();
                let file_type = entry.file_type()?;
                if file_type.is_dir() {
                    pending.push(path);
                } else if file_type.is_file() && is_draft(&path) {
                    drafts.insert(path);
                }
            }
        }

        Ok(drafts.into_iter().collect())
    }
}

/// `true` when `path` is a draft file name.
fn is_draft(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(DRAFT_SUFFIX))
}

/// Turn a model into a versioned JSON document.
///
/// The header is inserted when missing and validated when present, so a save can
/// neither produce an unversioned file (unreadable next launch) nor downgrade a
/// newer one.
fn encode_document<T: Serialize>(value: &T) -> Result<Value, WorkspaceError> {
    let mut document = serde_json::to_value(value).map_err(decode_error)?;

    if !document.is_object() {
        return Err(WorkspaceError::Schema(SchemaError::Malformed(format!(
            "a workspace document must be a JSON object carrying `{SCHEMA_VERSION_FIELD}`, \
             not {}",
            json_type_name(&document)
        ))));
    }

    if document.get(SCHEMA_VERSION_FIELD).is_some() {
        let found = read_schema_version(&document)?;
        if found > CURRENT_SCHEMA_VERSION {
            return Err(WorkspaceError::NewerSchema {
                found,
                supported: CURRENT_SCHEMA_VERSION,
            });
        }
        // An older document is upgraded before being written, so a save always
        // lands at the current version.
        return Ok(migrate_to_current(document)?);
    }

    if let Some(object) = document.as_object_mut() {
        object.insert(
            SCHEMA_VERSION_FIELD.to_string(),
            Value::from(CURRENT_SCHEMA_VERSION),
        );
    }
    Ok(document)
}

fn decode_error(error: serde_json::Error) -> WorkspaceError {
    WorkspaceError::Schema(SchemaError::Malformed(format!(
        "cannot decode the document: {error}"
    )))
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Per-path write coalescing.
///
/// An editor changes a document on every keystroke; each change should not be a
/// disk write, a `sync_all` and a directory-entry replace. The debouncer keeps
/// at most one write per path per window.
///
/// The edges are deliberately asymmetric:
///
/// * the **first** edit of a path writes immediately, so a crash one keystroke
///   later does not lose the whole edit;
/// * a **suppressed** edit is remembered as pending and keeps pushing the
///   deadline out, so a continuous burst flushes once typing stops instead of
///   never;
/// * [`Debouncer::take_due`] is the idle flush that writes the pending state.
///
/// A path is pending only when its newest state is *not* on disk, so a flush
/// never rewrites what was just written.
#[derive(Debug)]
pub struct Debouncer {
    window: Duration,
    /// When each path last asked to be written.
    last_request: HashMap<PathBuf, Instant>,
    /// Paths whose newest state is not on disk yet.
    pending: BTreeSet<PathBuf>,
}

impl Debouncer {
    /// A debouncer with the given coalescing window (`500 ms` for workspace
    /// saves, see [`super::SAVE_DEBOUNCE`]). A zero window is a pass-through.
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            last_request: HashMap::new(),
            pending: BTreeSet::new(),
        }
    }

    /// The coalescing window.
    pub fn window(&self) -> Duration {
        self.window
    }

    /// `true` when this request should actually write `path` now.
    ///
    /// `true` also means the caller takes responsibility for the write, so the
    /// path stops being pending. `false` means "someone wrote it moments ago":
    /// the newer state is remembered and [`Debouncer::take_due`] flushes it once
    /// the burst ends.
    pub fn should_write(&mut self, path: &Path) -> bool {
        let now = Instant::now();
        let due = self
            .last_request
            .get(path)
            .is_none_or(|last| now.duration_since(*last) >= self.window);

        self.last_request.insert(path.to_path_buf(), now);

        if due {
            self.pending.remove(path);
        } else {
            self.pending.insert(path.to_path_buf());
        }
        due
    }

    /// Every path whose window has elapsed, removing them from the queue.
    ///
    /// Call this from an idle tick; an empty result means nothing is due yet.
    pub fn take_due(&mut self) -> Vec<PathBuf> {
        let now = Instant::now();
        let window = self.window;
        let last_request = &self.last_request;

        let due: Vec<PathBuf> = self
            .pending
            .iter()
            .filter(|path| {
                last_request
                    .get(*path)
                    .is_none_or(|last| now.duration_since(*last) >= window)
            })
            .cloned()
            .collect();

        for path in &due {
            self.pending.remove(path);
            self.last_request.remove(path);
        }
        due
    }

    /// How many paths are waiting for an idle flush.
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// `true` when no path is waiting for an idle flush.
    pub fn is_idle(&self) -> bool {
        self.pending.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_version_header_is_stamped_on_a_plain_model() {
        let document = encode_document(&json!({ "name": "Demo" })).expect("a plain object encodes");
        assert_eq!(
            document[SCHEMA_VERSION_FIELD],
            json!(CURRENT_SCHEMA_VERSION)
        );

        // An existing header is kept rather than overwritten. Built by hand
        // because `json!` treats an identifier key as its own literal text.
        let mut already_versioned = json!({ "name": "Demo" });
        already_versioned[SCHEMA_VERSION_FIELD] = json!(CURRENT_SCHEMA_VERSION);
        let already =
            encode_document(&already_versioned).expect("an already-versioned document encodes");
        assert_eq!(already[SCHEMA_VERSION_FIELD], json!(CURRENT_SCHEMA_VERSION));
        assert_eq!(already["name"], json!("Demo"));
    }

    #[test]
    fn a_value_that_is_not_an_object_is_refused() {
        let error = encode_document(&json!([1, 2, 3])).expect_err("an array is not a document");
        assert!(matches!(
            error,
            WorkspaceError::Schema(SchemaError::Malformed(_))
        ));
        assert!(
            error.to_string().contains(SCHEMA_VERSION_FIELD),
            "the error should name the missing header: {error}"
        );
    }

    #[test]
    fn a_newer_document_is_refused_at_encode_time() {
        let future = CURRENT_SCHEMA_VERSION + 3;
        let mut newer = json!({ "name": "from a newer build" });
        newer[SCHEMA_VERSION_FIELD] = json!(future);

        let error = encode_document(&newer).expect_err("a future document is refused");
        match error {
            WorkspaceError::NewerSchema { found, supported } => {
                assert_eq!(found, future);
                assert_eq!(supported, CURRENT_SCHEMA_VERSION);
            }
            other => panic!("expected NewerSchema, got {other:?}"),
        }
    }

    #[test]
    fn a_zero_window_never_coalesces() {
        let mut debouncer = Debouncer::new(Duration::ZERO);
        let path = Path::new("a.json");
        assert!(debouncer.should_write(path));
        assert!(
            debouncer.should_write(path),
            "a zero window makes every request due"
        );
        assert!(
            debouncer.is_idle(),
            "an immediate write leaves nothing pending"
        );
        assert_eq!(debouncer.window(), Duration::ZERO);
    }

    #[test]
    fn a_long_window_suppresses_the_second_write() {
        let mut debouncer = Debouncer::new(Duration::from_secs(600));
        let path = Path::new("a.json");
        assert!(debouncer.should_write(path));
        assert!(debouncer.is_idle(), "the immediate write is on disk");
        assert!(!debouncer.should_write(path));
        assert_eq!(
            debouncer.pending_count(),
            1,
            "the suppressed edit is the only thing waiting"
        );
    }

    #[test]
    fn a_suppressed_edit_becomes_due_after_the_window() {
        // 200 ms is wide enough that the two adjacent calls below cannot
        // straddle it on a loaded machine, so the assertion tests the window
        // rather than scheduler luck.
        let mut debouncer = Debouncer::new(Duration::from_millis(200));
        let path = PathBuf::from("a.json");
        assert!(debouncer.should_write(&path));
        assert!(!debouncer.should_write(&path));
        assert!(debouncer.take_due().is_empty(), "the window is still open");

        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(debouncer.take_due(), vec![path]);
        assert!(debouncer.is_idle(), "take_due drains what it returns");
    }

    #[test]
    fn drafts_are_recognised_by_their_suffix() {
        assert!(is_draft(Path::new("a.json.draft")));
        assert!(!is_draft(Path::new("a.json")));
        assert!(!is_draft(Path::new("draft")));
    }
}
