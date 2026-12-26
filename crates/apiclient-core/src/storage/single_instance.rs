//! One writer per workspace. A path left behind by a crash is not evidence
//! of a running process. The OS releases the handle when its owner exits.
//! Never unlink the file on drop: a new owner could already have opened it.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// File name of the lock inside the workspace root.
pub const LOCK_FILE_NAME: &str = "apiclient.lock";

/// Why [`WorkspaceLock::acquire`] could not hand out the lock.
#[derive(Debug)]
pub enum LockError {
    /// Another process (or another lock in this process) holds the workspace.
    AlreadyRunning,
    /// The lock file could not be created, written, or inspected.
    Io(io::Error),
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning => {
                f.write_str("another Qingsun instance is already running for this workspace")
            }
            Self::Io(error) => write!(f, "could not open the workspace lock file: {error}"),
        }
    }
}

impl std::error::Error for LockError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::AlreadyRunning => None,
            Self::Io(error) => Some(error),
        }
    }
}

impl From<io::Error> for LockError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// The open handle is the lock. The PID is strictly diagnostic.
#[derive(Debug)]
pub struct WorkspaceLock {
    file: File,
    path: PathBuf,
}

impl WorkspaceLock {
    pub fn acquire(root: &Path) -> Result<Self, LockError> {
        fs::create_dir_all(root)?;
        let path = root.join(LOCK_FILE_NAME);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_SHARE_READ permits diagnostics but excludes writers and deletes.
            options.share_mode(1);
        }
        if let Ok(meta) = fs::symlink_metadata(&path)
            && !meta.is_file()
        {
            return Err(io::Error::other("expected a regular workspace lock file").into());
        }
        let mut file = match options.open(&path) {
            #[cfg(windows)]
            Err(e) if e.raw_os_error() == Some(32) => return Err(LockError::AlreadyRunning),
            other => other?,
        };
        #[cfg(not(windows))]
        match file.try_lock() {
            Ok(()) => (),
            Err(std::fs::TryLockError::WouldBlock) => return Err(LockError::AlreadyRunning),
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        file.set_len(0)?;
        writeln!(file, "{}", std::process::id())?;
        Ok(Self { file, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_held(&self) -> bool {
        self.file.metadata().is_ok()
    }
}
