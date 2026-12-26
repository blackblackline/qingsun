//! Single-instance locking and credential-store behaviour.
//!
//! The credential test uses an isolated scratch workspace on Windows and
//! a unique service name for native keyrings on other systems.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use apiclient_core::storage::{LockError, SecretStore, WorkspaceLock};

/// A throw-away directory that removes itself when the test ends.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default();
        // Cargo provides this to integration-test processes; the system temp
        // directory is only the fallback for a bare `rustc` run.
        let base = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let root = base.join(format!(
            "storage-lock-{label}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("scratch directory is created");
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn acquire_creates_the_lock_file_with_the_pid_inside() {
    let scratch = Scratch::new("acquire");
    let lock = WorkspaceLock::acquire(scratch.path()).expect("the workspace is unlocked");

    assert!(lock.is_held(), "the handle must stay open while held");
    let expected = scratch.path().join("apiclient.lock");
    assert_eq!(lock.path(), expected.as_path());
    assert!(lock.path().exists(), "the lock file is created");

    let written = fs::read_to_string(lock.path()).expect("the lock file is readable");
    assert_eq!(
        written.trim(),
        std::process::id().to_string(),
        "the lock file records the owning process id for diagnostics"
    );

    drop(lock);
}

#[test]
fn a_second_acquire_in_the_same_process_reports_already_running() {
    let scratch = Scratch::new("second");
    let first = WorkspaceLock::acquire(scratch.path()).expect("the first lock is granted");

    match WorkspaceLock::acquire(scratch.path()) {
        Err(LockError::AlreadyRunning) => {}
        Err(other) => panic!("expected AlreadyRunning, got {other:?}"),
        Ok(second) => panic!(
            "a second lock must not be granted while {} holds it",
            second.path().display()
        ),
    }

    // The failed attempt must not have disturbed the live owner.
    assert!(first.path().exists(), "the owner's lock file survives");
    drop(first);
}

#[test]
fn dropping_the_lock_releases_the_workspace() {
    let scratch = Scratch::new("release");
    let lock_path;

    {
        let lock = WorkspaceLock::acquire(scratch.path()).expect("the first lock is granted");
        lock_path = lock.path().to_path_buf();
        assert!(lock_path.exists());
    }

    assert!(
        lock_path.is_file(),
        "the stable path is reused after exit without an unlink race"
    );

    let again = WorkspaceLock::acquire(scratch.path()).expect("the workspace is unlocked again");
    assert!(again.path().exists());
    drop(again);
}

#[test]
fn restored_workspace_with_an_inactive_lock_opens_normally() {
    let scratch = Scratch::new("restored");
    let path = scratch.path().join("apiclient.lock");
    fs::write(&path, "4242424242\n").unwrap();
    let lock = WorkspaceLock::acquire(scratch.path()).expect("a stale PID is harmless");
    assert_eq!(
        fs::read_to_string(&path).unwrap().trim(),
        std::process::id().to_string()
    );
    assert!(matches!(
        WorkspaceLock::acquire(scratch.path()),
        Err(LockError::AlreadyRunning)
    ));
    drop(lock);
    assert!(WorkspaceLock::acquire(scratch.path()).is_ok());
}

#[test]
fn acquire_creates_a_missing_root_directory() {
    let scratch = Scratch::new("nested");
    let nested = scratch.path().join("deep").join("workspace");

    let lock = WorkspaceLock::acquire(&nested).expect("the nested root is created on demand");
    assert!(lock.path().exists());
    drop(lock);
}

#[test]
fn secret_store_round_trips_and_deletes() {
    // A unique service name keeps parallel runs and leftover entries apart.
    let service = format!("apiclient-test-{}", std::process::id());
    let key = "round-trip";
    let value = "s3cret-value-ünïcode";
    let scratch = Scratch::new("secrets");
    let store = SecretStore::for_workspace(scratch.path(), service.as_str());
    assert_eq!(store.service(), service.as_str());

    // A headless or locked-down host may not expose a credential store at all;
    // that is an environment limitation, not a defect in `SecretStore`.
    #[cfg(not(windows))]
    if let Err(error) = store.set(key, value) {
        eprintln!("skipping credential-store assertions: {error}");
        return;
    }
    #[cfg(windows)]
    store.set(key, value).expect("current-user DPAPI must work");

    assert_eq!(
        store.get(key).expect("the stored secret is readable"),
        Some(value.to_string()),
        "get returns exactly what set wrote"
    );

    store.set(key, "rotated").expect("overwriting succeeds");
    assert_eq!(
        store.get(key).expect("the rotated secret is readable"),
        Some("rotated".to_string()),
        "set replaces the previous value"
    );

    store.delete(key).expect("delete removes the entry");
    assert_eq!(
        store.get(key).expect("a deleted key is not an error"),
        None,
        "a missing secret reads as Ok(None), not an error"
    );

    // Deleting again stays successful: the post-condition already holds.
    store.delete(key).expect("delete is idempotent");
}

#[cfg(windows)]
fn credential_files(root: &Path) -> Vec<PathBuf> {
    fs::read_dir(root.join("secrets"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

#[cfg(windows)]
#[test]
fn dpapi_round_trip_reopens_ciphertext_in_the_current_workspace() {
    let scratch = Scratch::new("dpapi-reopen");
    let key = r"..\..\环境/开发:token";
    let value = "仅供测试-ü-ABC-0123456789";
    let store = SecretStore::for_workspace(scratch.path(), "ApiClient");
    assert_eq!(store.get(key).unwrap(), None);
    assert!(!scratch.path().join("secrets").exists());
    store.set(key, value).unwrap();
    drop(store);
    let files = credential_files(scratch.path());
    assert_eq!(files.len(), 1);
    let path = &files[0];
    assert_eq!(path.extension().unwrap(), "dpapi");
    let stem = path.file_stem().unwrap().to_str().unwrap();
    assert_eq!(stem.len(), 64);
    assert!(stem.bytes().all(|b| b.is_ascii_hexdigit()));
    let bytes = fs::read(path).unwrap();
    assert!(
        !bytes
            .windows(value.len())
            .any(|part| part == value.as_bytes())
    );
    let reopened = SecretStore::for_workspace(scratch.path(), "ApiClient");
    assert_eq!(reopened.get(key).unwrap().as_deref(), Some(value));
    let other = SecretStore::for_workspace(scratch.path(), "AnotherService");
    assert_eq!(other.get(key).unwrap(), None);
    let separate = SecretStore::for_workspace(&scratch.path().join("other"), "ApiClient");
    assert_eq!(separate.get(key).unwrap(), None);
    separate.set(key, "other").unwrap();
    assert_eq!(reopened.get(key).unwrap().as_deref(), Some(value));
    reopened.set(key, "").unwrap();
    assert_eq!(reopened.get(key).unwrap().as_deref(), Some(""));
}

#[cfg(windows)]
#[test]
fn dpapi_rejects_swapped_and_corrupt_files_until_explicit_replacement() {
    let scratch = Scratch::new("dpapi-corrupt");
    let store = SecretStore::for_workspace(scratch.path(), "ApiClient");
    store.set("a", "alpha").unwrap();
    let first = credential_files(scratch.path()).pop().unwrap();
    store.set("b", "beta").unwrap();
    let second = credential_files(scratch.path())
        .into_iter()
        .find(|path| path != &first)
        .unwrap();
    fs::copy(&first, &second).unwrap();
    assert!(
        store.get("b").is_err(),
        "each file belongs to a distinct key"
    );
    fs::write(&second, b"truncated").unwrap();
    assert!(store.get("b").is_err());
    assert_eq!(fs::read(&second).unwrap(), b"truncated");
    store.set("b", "retyped").unwrap();
    assert_eq!(store.get("b").unwrap().as_deref(), Some("retyped"));
    assert_eq!(store.get("a").unwrap().as_deref(), Some("alpha"));
}

#[cfg(windows)]
#[test]
fn dpapi_write_failure_does_not_fall_back_to_another_location() {
    let scratch = Scratch::new("dpapi-blocked");
    fs::write(scratch.path().join("secrets"), b"occupied").unwrap();
    let store = SecretStore::for_workspace(scratch.path(), "ApiClient");
    let error = store.set("blocked", "private-test-value").unwrap_err();
    assert!(!error.to_string().contains("private-test-value"));
    assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 1);
    assert_eq!(
        fs::read(scratch.path().join("secrets")).unwrap(),
        b"occupied"
    );
}
