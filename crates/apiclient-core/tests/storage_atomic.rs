//! Task 3a conformance tests: atomic replacement, schema-aware loading, drafts
//! and write debouncing.
//!
//! These were written before `storage` existed (TDD red phase). The first run
//! failed at compile time with "unresolved import `apiclient_core::storage`" —
//! that is the red phase, not a bug in the tests.
//!
//! Every test writes into `CARGO_TARGET_TMPDIR` (a stable scratch area cargo
//! hands to integration tests) and names its own subdirectory, so tests can run
//! in parallel and leave nothing behind.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use apiclient_core::model::{CURRENT_SCHEMA_VERSION, Collection};
use apiclient_core::storage::{
    Debouncer, Workspace, WorkspaceError, commit_draft, draft_path, stage_draft, write_atomically,
    write_with_draft,
};
use serde_json::json;

// ---------------------------------------------------------------------------
// Scratch directories
// ---------------------------------------------------------------------------

static SCRATCH_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A throw-away directory that removes itself, so a failing assertion does not
/// leave debris behind on the machine.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default();
        // Cargo provides this to integration-test processes at run time; the
        // system temp directory is only the fallback for a bare `rustc` run.
        let base = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let root = base.join(format!(
            "storage-{label}-{}-{unique}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("scratch directory is created");
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }

    fn join(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    /// Paths directly inside `dir`, for "no stray files" assertions.
    fn entries(&self) -> BTreeSet<String> {
        fs::read_dir(&self.root)
            .expect("the scratch directory is readable")
            .map(|entry| {
                entry
                    .expect("the directory entry is readable")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn read(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|error| panic!("reading {} failed: {error}", path.display()))
}

fn names(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_string()).collect()
}

// ---------------------------------------------------------------------------
// Requirement 1: overwriting an existing file must actually replace it
// ---------------------------------------------------------------------------

/// The defining Windows hazard: replacing an existing destination used to fail,
/// and a "delete then rename" workaround leaves a window where the file does not
/// exist at all. The second write must both succeed and leave exactly the new
/// bytes — including truncation, so a shorter payload cannot leave the tail of
/// the previous one behind.
#[test]
fn a_second_write_replaces_the_previous_content_completely() {
    let scratch = Scratch::new("overwrite");
    let target = scratch.join("demo.apicollection.json");

    let first: &[u8] =
        br#"{"schemaVersion":1,"name":"first","padding":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#;
    let second: &[u8] = br#"{"schemaVersion":1,"name":"second"}"#;
    assert!(
        first.len() > second.len(),
        "the test must shrink the payload to prove truncation"
    );

    write_atomically(&target, first).expect("the first write creates the file");
    assert_eq!(read(&target), first);

    write_atomically(&target, second).expect("overwriting an existing file must succeed");
    assert_eq!(
        read(&target),
        second,
        "the second write must replace the bytes, not append to or partially truncate them"
    );

    assert_eq!(
        scratch.entries(),
        names(&["demo.apicollection.json"]),
        "a completed write must not leave a temp file behind"
    );
}

// ---------------------------------------------------------------------------
// Requirement 2: a write to a path that does not exist yet
// ---------------------------------------------------------------------------

#[test]
fn a_write_creates_a_file_that_does_not_exist_yet() {
    let scratch = Scratch::new("fresh");
    let target = scratch.join("demo.apienvironment.json");
    assert!(!target.exists());

    let bytes: &[u8] = br#"{"schemaVersion":1,"name":"Staging"}"#;
    write_atomically(&target, bytes).expect("writing a new file succeeds");

    assert!(target.is_file(), "the target must exist as a regular file");
    assert_eq!(read(&target), bytes);
    assert_eq!(scratch.entries(), names(&["demo.apienvironment.json"]));
}

/// The workspace owns the directory tree, so saving the first file into a
/// not-yet-created subdirectory has to work instead of failing with ENOENT.
#[test]
fn a_write_creates_missing_parent_directories() {
    let scratch = Scratch::new("nested");
    let target = scratch.join("collections/team/demo.apicollection.json");

    write_atomically(&target, b"{}").expect("missing parent directories are created");
    assert_eq!(read(&target), b"{}".to_vec());
}

// ---------------------------------------------------------------------------
// Requirement 3: a newer schema is refused and never written back
// ---------------------------------------------------------------------------

/// A file written by a newer build must be refused as `NewerSchema`, and the
/// byte comparison afterwards is the point of the test: the refusal path must
/// not normalise, reformat or migrate the file on disk, because a downgraded
/// copy is silent data loss for the build that wrote it.
#[test]
fn a_future_schema_version_is_refused_and_the_file_is_left_byte_identical() {
    let scratch = Scratch::new("future");
    let workspace = Workspace::open(scratch.path()).expect("the workspace opens");

    let future = CURRENT_SCHEMA_VERSION + 1;
    let target = scratch.join("future.apienvironment.json");
    let original = format!(
        "{{\n  \"schemaVersion\": {future},\n  \"name\": \"from a newer build\",\n  \
         \"unknownToThisBuild\": {{ \"nested\": [1, 2, 3] }}\n}}\n"
    );
    fs::write(&target, original.as_bytes()).expect("the fixture file is written");
    let before = read(&target);

    let error = workspace
        .load_versioned_json(&target)
        .expect_err("a newer schema version must be refused");
    match &error {
        WorkspaceError::NewerSchema { found, supported } => {
            assert_eq!(*found, future);
            assert_eq!(*supported, CURRENT_SCHEMA_VERSION);
        }
        other => panic!("expected NewerSchema, got {other:?}"),
    }
    assert!(
        error.to_string().contains("newer"),
        "the error should explain the version gap: {error}"
    );

    // The typed loader must refuse the same file in the same way.
    let typed: Result<Collection, WorkspaceError> = workspace.load_json(&target);
    assert!(
        matches!(typed, Err(WorkspaceError::NewerSchema { .. })),
        "the typed loader must refuse a newer schema too"
    );

    assert_eq!(
        read(&target),
        before,
        "a refused document must never be rewritten"
    );
}

// ---------------------------------------------------------------------------
// Requirement 4: a current-version document reads back into the model
// ---------------------------------------------------------------------------

#[test]
fn a_current_version_document_loads_back_into_the_model() {
    let scratch = Scratch::new("current");
    let workspace = Workspace::open(scratch.path()).expect("the workspace opens");
    let target = scratch.join("demo.apicollection.json");

    let collection = Collection::new("Demo");
    workspace
        .save_json(&target, &collection)
        .expect("the collection is saved");

    let loaded: Collection = workspace
        .load_json(&target)
        .expect("a file this build wrote must load");
    assert_eq!(loaded, collection);

    // `save_json` stamps the header, because the model itself has no
    // `schemaVersion` field and a workspace file without one is unreadable.
    let raw = workspace
        .load_versioned_json(&target)
        .expect("the versioned document loads");
    assert_eq!(raw["schemaVersion"], json!(CURRENT_SCHEMA_VERSION));
    assert_eq!(raw["name"], json!("Demo"));

    assert_eq!(
        scratch.entries(),
        names(&["demo.apicollection.json"]),
        "a save must not leave a draft or a temp file behind"
    );
}

/// A hand-written document with no `schemaVersion` is not silently upgraded in
/// memory and accepted: it is malformed, and saying so is the safe failure.
#[test]
fn a_document_without_a_schema_version_is_malformed() {
    let scratch = Scratch::new("unversioned");
    let workspace = Workspace::open(scratch.path()).expect("the workspace opens");
    let target = scratch.join("legacy.json");
    let original: &[u8] = br#"{"name":"no version here"}"#;
    fs::write(&target, original).expect("the fixture is written");

    let error = workspace
        .load_versioned_json(&target)
        .expect_err("an unversioned document is refused");
    assert!(
        matches!(error, WorkspaceError::Schema(_)),
        "expected Schema(Malformed), got {error:?}"
    );
    assert_eq!(read(&target), original);
}

// ---------------------------------------------------------------------------
// Requirement 5: drafts are staged before the real file and cleaned after
// ---------------------------------------------------------------------------

/// The draft is the crash-recovery copy: it must exist while the real file is
/// still the old one, and it must be gone once the real file is in place.
/// Committing through a rename is what makes both halves true.
#[test]
fn a_draft_is_staged_before_the_real_file_and_cleaned_up_after_commit() {
    let scratch = Scratch::new("draft");
    let workspace = Workspace::open(scratch.path()).expect("the workspace opens");
    let target = scratch.join("staged.apicollection.json");
    let bytes: &[u8] = br#"{"schemaVersion":1,"name":"staged"}"#;

    let draft = stage_draft(&target, bytes).expect("the draft is staged");
    assert_eq!(
        draft,
        draft_path(&target),
        "the draft lives next to the target, named after it"
    );
    assert!(
        !target.exists(),
        "staging a draft must not touch the real file"
    );
    assert_eq!(read(&draft), bytes, "the draft holds the new content");
    assert_eq!(
        workspace
            .recover_drafts()
            .expect("draft recovery scans the workspace"),
        vec![draft.clone()],
        "an uncommitted draft is exactly what recovery must find"
    );

    commit_draft(&target).expect("the draft is committed");
    assert_eq!(read(&target), bytes, "the real file now has the new bytes");
    assert!(
        !draft.exists(),
        "a committed draft is renamed onto the target, so it cannot survive"
    );
    assert!(
        workspace
            .recover_drafts()
            .expect("draft recovery scans the workspace")
            .is_empty(),
        "nothing is left to recover after a successful save"
    );
    assert_eq!(scratch.entries(), names(&["staged.apicollection.json"]));
}

/// `write_with_draft` is the one-shot form of the same sequence.
#[test]
fn a_complete_draft_write_leaves_only_the_target() {
    let scratch = Scratch::new("draft-once");
    let target = scratch.join("once.json");
    let bytes: &[u8] = br#"{"schemaVersion":1,"name":"once"}"#;

    write_with_draft(&target, bytes).expect("the draft write succeeds");
    assert_eq!(read(&target), bytes);
    assert_eq!(scratch.entries(), names(&["once.json"]));
}

/// If the final replace fails, the draft must survive: deleting it would throw
/// away the only copy of the user's newest edits.
#[test]
fn a_failed_commit_keeps_the_draft_for_recovery() {
    let scratch = Scratch::new("draft-kept");
    let workspace = Workspace::open(scratch.path()).expect("the workspace opens");

    // A directory occupies the target path, so replacing it with a file cannot
    // succeed on either platform.
    let target = scratch.join("occupied.json");
    fs::create_dir_all(target.join("blocker")).expect("the blocker directory is created");

    let bytes: &[u8] = br#"{"schemaVersion":1,"name":"pending edit"}"#;
    write_with_draft(&target, bytes).expect_err("replacing a directory with a file must fail");

    let draft = draft_path(&target);
    assert_eq!(
        read(&draft),
        bytes,
        "a failed commit must leave the draft intact"
    );
    assert!(target.is_dir(), "the blocked target is untouched");
    assert_eq!(
        workspace
            .recover_drafts()
            .expect("draft recovery scans the workspace"),
        vec![draft]
    );
}

/// Recovery walks the whole workspace, including nested collection folders, and
/// ignores everything that is not a draft.
#[test]
fn draft_recovery_finds_nested_drafts() {
    let scratch = Scratch::new("draft-nested");
    let workspace = Workspace::open(scratch.path()).expect("the workspace opens");

    let shallow = scratch.join("a.json.draft");
    let nested = scratch.join("collections/team/b.json.draft");
    fs::create_dir_all(nested.parent().expect("the nested draft has a parent"))
        .expect("the nested directory is created");
    fs::write(&shallow, b"{}").expect("fixture");
    fs::write(&nested, b"{}").expect("fixture");
    fs::write(scratch.join("c.json"), b"{}").expect("an unrelated file is ignored");

    let mut found = workspace
        .recover_drafts()
        .expect("draft recovery scans the workspace");
    found.sort();
    let mut expected = vec![shallow, nested];
    expected.sort();
    assert_eq!(found, expected);
}

// ---------------------------------------------------------------------------
// Requirement 6: debouncing
// ---------------------------------------------------------------------------

/// Typing must not hit the disk on every keystroke: the first edit of a path
/// writes, the rest of the burst is coalesced, and a different path keeps its
/// own window.
#[test]
fn the_debouncer_coalesces_writes_inside_the_window() {
    let mut debouncer = Debouncer::new(Duration::from_secs(60));
    let first = PathBuf::from("collections/demo.apicollection.json");
    let second = PathBuf::from("environments/staging.apienvironment.json");

    assert!(
        debouncer.should_write(&first),
        "the first edit of a path goes straight to disk"
    );
    assert!(
        !debouncer.should_write(&first),
        "a second edit inside the window must be coalesced"
    );
    assert!(
        debouncer.should_write(&second),
        "a different path has its own window"
    );
    assert!(
        !debouncer.should_write(&second),
        "the second path coalesces on its own too"
    );
    assert!(
        debouncer.take_due().is_empty(),
        "nothing is due while a long window is still open"
    );
    assert_eq!(
        debouncer.pending_count(),
        2,
        "both coalesced paths stay queued for the idle flush"
    );
}

/// `take_due` is the idle flush: once the window has elapsed it returns the
/// paths whose newest state is still only in memory, and drains them so the next
/// tick does not rewrite the same document.
#[test]
fn take_due_returns_the_pending_paths_and_drains_them() {
    // A wide window keeps the two adjacent calls in the same burst, so the
    // assertions test coalescing rather than scheduler luck.
    let mut debouncer = Debouncer::new(Duration::from_millis(500));
    let path = PathBuf::from("collections/demo.apicollection.json");

    assert!(debouncer.should_write(&path), "the first edit writes");
    assert!(
        !debouncer.should_write(&path),
        "the second edit is coalesced"
    );
    assert!(
        debouncer.take_due().is_empty(),
        "the window has not elapsed yet"
    );

    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        debouncer.take_due(),
        vec![path.clone()],
        "an elapsed window makes the suppressed path due"
    );
    assert!(
        debouncer.take_due().is_empty(),
        "take_due drains what it returns"
    );
    assert_eq!(debouncer.pending_count(), 0);

    assert!(
        debouncer.should_write(&path),
        "a flushed path starts a new window"
    );
}

// ---------------------------------------------------------------------------
// Workspace paths
// ---------------------------------------------------------------------------

/// A relative path is resolved against the workspace root, so callers never have
/// to know where the workspace lives; an absolute path is taken as is.
#[test]
fn relative_paths_resolve_against_the_workspace_root() {
    let scratch = Scratch::new("resolve");
    let workspace = Workspace::open(scratch.path()).expect("the workspace opens");

    workspace
        .save_json(
            Path::new("collections/demo.json"),
            &json!({ "name": "Demo" }),
        )
        .expect("a relative save lands inside the workspace");
    assert!(scratch.join("collections/demo.json").is_file());

    let loaded: serde_json::Value = workspace
        .load_json(Path::new("collections/demo.json"))
        .expect("the relative load finds the file");
    assert_eq!(loaded["name"], json!("Demo"));

    let absolute = scratch.join("absolute.json");
    write_atomically(&absolute, br#"{"schemaVersion":1}"#).expect("absolute write");
    let absolute_value: serde_json::Value = workspace
        .load_json(&absolute)
        .expect("an absolute path is not rewritten under the root");
    assert_eq!(
        absolute_value["schemaVersion"],
        json!(CURRENT_SCHEMA_VERSION)
    );
}

/// Saving a document that already declares a newer version would be a downgrade
/// write, so it is refused before anything touches the disk.
#[test]
fn saving_a_newer_versioned_document_is_refused() {
    let scratch = Scratch::new("save-newer");
    let workspace = Workspace::open(scratch.path()).expect("the workspace opens");
    let target = scratch.join("newer.json");

    let newer = json!({
        "schemaVersion": CURRENT_SCHEMA_VERSION + 1,
        "name": "from a newer build",
    });
    let error = workspace
        .save_json(&target, &newer)
        .expect_err("writing a newer document back must be refused");
    assert!(
        matches!(error, WorkspaceError::NewerSchema { .. }),
        "expected NewerSchema, got {error:?}"
    );
    assert!(
        !target.exists(),
        "a refused save must not create or truncate the file"
    );
}
