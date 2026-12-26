//! Crash-safe file replacement.
//!
//! Every write in a workspace goes through this module, because the failure it
//! guards against is not hypothetical: a process killed mid-save must never
//! leave a collection file half-written.
//!
//! # Why not "delete, then rename"
//!
//! The tempting Windows workaround for "rename onto an existing file fails" is
//! to delete the destination first and then rename. That is **not atomic**:
//! there is a window in which the destination does not exist, and a crash there
//! loses the user's entire file — not just the newest edit. Nothing in this
//! module deletes the destination before replacing it.
//!
//! # The replacement primitive
//!
//! Replacement is [`std::fs::rename`], whose Windows implementation *is*
//! `MoveFileExW(lpExistingFileName, lpNewFileName, MOVEFILE_REPLACE_EXISTING)`
//! — the single directory-entry swap this design requires. The upstream
//! implementation lives in `library/std/src/sys/pal/windows/fs.rs`:
//!
//! ```text
//! pub fn rename(old: &Path, new: &Path) -> io::Result<()> {
//!     let old = maybe_verbatim(old)?;
//!     let new = maybe_verbatim(new)?;
//!     cvt(unsafe { c::MoveFileExW(old.as_ptr(), new.as_ptr(), c::MOVEFILE_REPLACE_EXISTING) })?;
//!     Ok(())
//! }
//! ```
//!
//! Calling `windows-sys` directly would compile to the same instruction, but
//! this crate is `#![forbid(unsafe_code)]` at the root — a policy a `windows-sys`
//! call would have to break crate-wide, not locally. Going through std keeps the
//! ban intact and still gets `MOVEFILE_REPLACE_EXISTING`, because that is what
//! std passes. std additionally prefers `FileRenameInfoEx` on Windows 10 1607+
//! where the filesystem supports it, which is still a single atomic
//! `FileRenameInfoEx` swap, never a delete.
//!
//! One standard flag is *not* set this way: `MOVEFILE_WRITE_THROUGH`. It governs
//! when the directory-entry change is flushed to the volume, not whether the
//! swap is atomic, so it cannot produce a half-written file. Content durability
//! is handled separately and on purpose: [`write_and_sync`] calls `sync_all` on
//! the staged file *before* the rename, so the bytes are on disk before the name
//! flips. The residual exposure is that a power cut immediately after a
//! successful save may lose that save — it can never corrupt the previous one.
//!
//! # Staging strategy
//!
//! 1. write the bytes to a unique sibling temp file, and `sync_all` it;
//! 2. replace the destination with that temp file in one call;
//! 3. remove the temp file if step 2 failed, so no debris accumulates.
//!
//! Because the temp file lives in the same directory as the destination, the
//! replacement never crosses a volume, which `MoveFileExW` cannot do.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Suffix appended to a target's file name to form its draft path.
///
/// The draft keeps the full original name, so `a.json` drafts as `a.json.draft`
/// and sits next to the file it belongs to; that keeps recovery cheap (no
/// central index) and makes a stray draft obvious in a directory listing.
pub const DRAFT_SUFFIX: &str = ".draft";

/// Suffix of the short-lived staging file used by [`write_atomically`].
const TEMP_SUFFIX: &str = ".tmp";

/// Makes concurrent writers in one process pick distinct temp names.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Write `bytes` to `path`, replacing any existing file in one step.
///
/// Parent directories are created as needed, because a workspace save may be
/// the first thing to mention a folder that only exists in the collection tree.
///
/// # Errors
///
/// Returns the first I/O error and leaves the destination untouched when the
/// replacement itself fails.
pub fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    create_parent_directories(path)?;

    let temp = temp_path(path);
    write_and_sync(&temp, bytes)?;

    match replace_file(&temp, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            // Best effort: the caller needs the original error, not a cleanup
            // error, and a leftover temp file is harmless (unlike a truncated
            // destination).
            let _ = fs::remove_file(&temp);
            Err(error)
        }
    }
}

/// Move `source` onto `target`, replacing `target` if it already exists.
///
/// This is the primitive behind both [`write_atomically`] and
/// [`commit_draft`]. It is a single filesystem operation on both supported
/// platforms — `MoveFileExW` with `MOVEFILE_REPLACE_EXISTING` on Windows,
/// `rename(2)` on Unix — so a crash leaves either the old contents or the new
/// contents: never neither, and never a mixture.
///
/// # Errors
///
/// Returns the OS error when the source is missing, the two paths are on
/// different volumes, or the target cannot be replaced (for example when a
/// directory occupies the target path).
pub fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    fs::rename(source, target)
}

/// The draft path belonging to `target`.
///
/// Drafts live beside their target rather than in a scratch directory so that
/// promoting one is a rename on the same volume, and so that two workspaces can
/// never collide over a shared temp directory.
pub fn draft_path(target: &Path) -> PathBuf {
    let file_name = target
        .file_name()
        .map(|name| {
            let mut name = name.to_os_string();
            name.push(DRAFT_SUFFIX);
            name
        })
        .unwrap_or_else(|| std::ffi::OsString::from("apiclient-draft"));
    target.with_file_name(file_name)
}

/// Write the new contents to `<target>.draft` and leave them there.
///
/// The draft is the crash-recovery copy: it exists, complete, while the real
/// file is still the previous version. [`commit_draft`] promotes it.
///
/// # Errors
///
/// Returns any I/O error; a partially written draft is removed so recovery
/// never offers truncated content.
pub fn stage_draft(target: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let draft = draft_path(target);
    create_parent_directories(&draft)?;

    if let Err(error) = write_and_sync(&draft, bytes) {
        let _ = fs::remove_file(&draft);
        return Err(error);
    }
    Ok(draft)
}

/// Promote `<target>.draft` onto `target`.
///
/// The rename both installs the new contents and removes the draft name, so a
/// successful commit cannot leave a draft behind.
///
/// # Errors
///
/// On failure the draft is deliberately **kept**: it holds the only copy of the
/// newest edits, and [`Workspace::recover_drafts`](super::Workspace::recover_drafts)
/// reports it on the next open.
pub fn commit_draft(target: &Path) -> io::Result<()> {
    replace_file(&draft_path(target), target)
}

/// Stage a draft and commit it in one call.
///
/// This is the sequence every workspace save uses; on a failed commit the draft
/// survives so the next open can offer recovery.
///
/// # Errors
///
/// Returns the first I/O error from staging or committing.
pub fn write_with_draft(target: &Path, bytes: &[u8]) -> io::Result<()> {
    stage_draft(target, bytes)?;
    commit_draft(target)
}

/// Write `bytes` and flush them to the physical disk.
fn write_and_sync(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    file.write_all(bytes)?;
    // Without this, the rename can land before the contents do and a power cut
    // produces an empty or short file under the new name.
    file.sync_all()
}

/// Create the directory holding `path`, when it names one.
fn create_parent_directories(path: &Path) -> io::Result<()> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => fs::create_dir_all(parent),
        _ => Ok(()),
    }
}

/// A temp path next to `path` that no other writer in this process will pick.
fn temp_path(path: &Path) -> PathBuf {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let file_name = path
        .file_name()
        .map(|name| {
            let mut name = name.to_os_string();
            name.push(format!(
                ".{}.{counter}.{nanos}{TEMP_SUFFIX}",
                std::process::id()
            ));
            name
        })
        .unwrap_or_else(|| std::ffi::OsString::from("apiclient-write.tmp"));
    path.with_file_name(file_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draft_sits_next_to_its_target_and_keeps_the_whole_name() {
        assert_eq!(
            draft_path(Path::new("collections/demo.apicollection.json")),
            PathBuf::from("collections/demo.apicollection.json.draft")
        );
        assert_eq!(DRAFT_SUFFIX, ".draft");
    }

    #[test]
    fn temp_paths_are_unique_and_share_the_target_directory() {
        let target = Path::new("collections/demo.json");
        let first = temp_path(target);
        let second = temp_path(target);
        assert_ne!(first, second, "two writers must not share a temp name");
        assert_eq!(first.parent(), target.parent());
        assert!(
            first
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(TEMP_SUFFIX)),
            "a temp file must be recognisable: {}",
            first.display()
        );
    }
}
