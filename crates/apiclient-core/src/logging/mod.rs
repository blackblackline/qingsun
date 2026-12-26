//! Application logging: one daily-rotated file, and the redaction rules that
//! every log line carrying request metadata must pass through.
//!
//! # What this module deliberately does *not* do
//!
//! The subscriber installed by [`init_logging`] is the plain `fmt` layer writing
//! to a rolling file. Nothing here installs a layer that serialises a request or
//! response body, and no `Debug`/`Display` implementation in this crate prints a
//! body. **Bodies are never logged by default**; a caller that genuinely needs
//! the payload has to pass it through [`Redactor::redact_text`] itself and say so
//! in the call, which makes the decision explicit and reviewable instead of
//! silent.
//!
//! # Rotation and retention
//!
//! `tracing-appender` rolls the file once per day and dates it in UTC. Files are
//! named `apiclient.<YYYY-MM-DD>.log` inside the directory handed to
//! [`init_logging`], and the appender keeps the **seven most recent** files,
//! deleting the oldest whenever a new one is opened (`max_log_files(7)`).
//!
//! Retention is a file count, not an age: the guarantee is "at most seven daily
//! files", which is what bounds disk use. A machine that logs for a month ends up
//! with the last seven days on which the application actually ran.

pub mod redact;

use std::path::{Path, PathBuf};

use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::Rotation;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::prelude::*;

pub use redact::{REDACTED, Redactor};

/// The file name prefix every rotated log file starts with.
pub const LOG_FILE_PREFIX: &str = "apiclient";

/// The suffix after the date, so the file opens in a text editor and shows up in
/// a `*.log` filter.
pub const LOG_FILE_SUFFIX: &str = "log";

/// How many daily files are kept before the oldest is deleted.
///
/// This is the number of files the user should end up seeing. The appender's
/// own limit is set one higher (see [`MAX_LOG_FILES_SETTING`]) because its
/// documentation warns that "the exact number of retained files can sometimes
/// dip below the maximum, so if you need to retain `m` log files, specify a max
/// of `m + 1`".
pub const LOG_RETENTION_DAYS: usize = 7;

/// The value actually handed to `max_log_files`, one above the retained count.
const MAX_LOG_FILES_SETTING: usize = LOG_RETENTION_DAYS + 1;

/// Default level when `RUST_LOG` is absent.
///
/// `info` keeps a normal run quiet. `RUST_LOG=apiclient_core=debug` widens it for
/// a bug report without changing this default.
pub const DEFAULT_LOG_FILTER: &str = "info";

/// Keeps the asynchronous file writer alive and flushes it on drop.
///
/// The non-blocking appender hands records to a worker thread. Dropping this
/// guard joins that thread, so the last lines of a session — normally the ones
/// that explain the crash — reach the disk. Dropping it early therefore loses
/// them: bind it for the whole run.
#[must_use = "dropping the guard stops the writer; bind it for the whole run"]
pub struct LogGuard {
    writer: Option<WorkerGuard>,
}

impl LogGuard {
    /// Flush the pending records and stop the writer thread.
    ///
    /// Done automatically by `Drop`; an explicit call makes shutdown ordering
    /// obvious in `main`.
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        if let Some(writer) = self.writer.take() {
            drop(writer);
        }
    }
}

impl Drop for LogGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

impl std::fmt::Debug for LogGuard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LogGuard")
            .field("active", &self.writer.is_some())
            .finish()
    }
}

/// Everything that can stop logging from starting.
///
/// None of these is fatal to the application: logging is a diagnostic aid, so a
/// caller reports the error and keeps running rather than refusing to start.
#[derive(Debug)]
pub enum LogError {
    /// The path cannot be used as a log directory (missing permissions, or a
    /// regular file sitting where the directory belongs).
    Directory { path: PathBuf, message: String },
    /// The directory is fine but the appender could not be built.
    Io { path: PathBuf, message: String },
    /// A global subscriber is already installed. `tracing` allows exactly one per
    /// process, so this is a programming error, reported instead of panicking.
    AlreadyInitialized { message: String },
}

impl std::fmt::Display for LogError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Directory { path, message } => {
                let path = path.display();
                write!(formatter, "log directory {path} is unusable: {message}")
            }
            Self::Io { path, message } => {
                let path = path.display();
                write!(
                    formatter,
                    "could not start file logging in {path}: {message}"
                )
            }
            Self::AlreadyInitialized { message } => {
                write!(formatter, "logging is already initialized: {message}")
            }
        }
    }
}

impl std::error::Error for LogError {}

/// Install the process-wide subscriber that writes to daily files under
/// `log_dir`.
///
/// The directory is created if it does not exist. Records go to
/// `apiclient.<YYYY-MM-DD>.log`, the seven newest files are kept, and the level
/// comes from `RUST_LOG` (falling back to [`DEFAULT_LOG_FILTER`]).
///
/// Returns the guard that must be kept alive: dropping it flushes and stops the
/// writer.
pub fn init_logging(log_dir: &Path) -> Result<LogGuard, LogError> {
    // Validate the destination before touching the global subscriber, so a bad
    // path is reported as a path problem and not as "already initialized".
    if log_dir.exists() && !log_dir.is_dir() {
        return Err(LogError::Directory {
            path: log_dir.to_path_buf(),
            message: String::from("a regular file occupies this path"),
        });
    }
    std::fs::create_dir_all(log_dir).map_err(|error| LogError::Directory {
        path: log_dir.to_path_buf(),
        message: error.to_string(),
    })?;

    let appender = tracing_appender::rolling::RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(LOG_FILE_PREFIX)
        .filename_suffix(LOG_FILE_SUFFIX)
        .max_log_files(MAX_LOG_FILES_SETTING)
        .build(log_dir)
        .map_err(|error| LogError::Io {
            path: log_dir.to_path_buf(),
            message: error.to_string(),
        })?;

    let (writer, guard) = tracing_appender::non_blocking(appender);

    // A plain `fmt` layer and nothing else: no payload layer, no `Debug` dump of
    // a request. ANSI is off because the destination is a file, and the remaining
    // defaults (target and level on, thread ids off) are what a log reader wants.
    let layer = tracing_subscriber::fmt::layer()
        .with_writer(writer)
        .with_ansi(false);
    let subscriber = tracing_subscriber::registry().with(layer);

    // An unparsable `RUST_LOG` falls back to the default rather than failing the
    // run: a typo in an environment variable must not stop the application.
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_FILTER));
    let subscriber = subscriber.with(filter);

    // `set_global_default` reports a second install as an error; the `init()`
    // helpers would panic instead, and a logging failure must not abort the app.
    if let Err(error) = tracing::subscriber::set_global_default(subscriber) {
        // Dropping the guard here stops the worker this attempt spawned, so a
        // refused install leaves no thread and no open file behind.
        drop(guard);
        return Err(LogError::AlreadyInitialized {
            message: error.to_string(),
        });
    }

    Ok(LogGuard {
        writer: Some(guard),
    })
}
