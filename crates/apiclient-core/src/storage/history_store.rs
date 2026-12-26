//! Reading and writing request history, one file per UTC day.
//!
//! A day per file rather than one growing file, because:
//!
//! 1. **Retention is by age**, and deleting a day is deleting a file — no
//!    read-modify-write of a 500-entry document to drop the oldest 50.
//! 2. **Startup reads only what it shows.** The panel opens on the most recent
//!    day, so loading a week of history on every launch would be time spent on
//!    data nobody is looking at yet.
//!
//! A corrupt file is skipped, not fatal. History is a convenience; refusing to
//! open the workspace because one day's file lost a byte would be the wrong
//! trade.

use std::path::{Path, PathBuf};

use crate::model::HistoryEntry;
use crate::storage::clock;
use crate::storage::workspace::{Workspace, WorkspaceError};

/// Reads one day file without the collection schema gate.
///
/// `Workspace::load_json` runs documents through the *collection* migration
/// chain, which would reject a history file that declares its own version 1
/// against the collection's current version. History evolves separately, so it
/// gets its own reader — and its own version check, below.
fn read_day(workspace: &Workspace, date: &str) -> Option<HistoryDay> {
    let bytes = std::fs::read(workspace.resolve(&day_path(date))).ok()?;
    let day: HistoryDay = serde_json::from_slice(&bytes).ok()?;
    // Refuse a version from the future rather than misreading its fields.
    if day.schema_version > history_schema_version() {
        return None;
    }
    Some(day)
}

/// A day's entries, as stored on disk.
///
/// Versioned separately from collections: history has its own evolution, and
/// tying the two together would let a change in one force a migration in the
/// other.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryDay {
    #[serde(default = "history_schema_version")]
    pub schema_version: u32,
    pub date: String,
    #[serde(default)]
    pub entries: Vec<HistoryEntry>,
}

/// The version this build writes for a history document.
fn history_schema_version() -> u32 {
    1
}

/// The workspace-relative path for `date` (`YYYY-MM-DD`).
pub fn day_path(date: &str) -> PathBuf {
    PathBuf::from(format!("history/{date}.json"))
}

/// Appends one entry to the file for its own day.
///
/// Read-modify-write is safe here because only the UI thread writes history, and
/// a day's file is small — the race a lock would guard against cannot happen.
pub fn append(workspace: &Workspace, entry: &HistoryEntry) -> Result<(), WorkspaceError> {
    let date = clock::utc_date(entry.at_ms);
    let mut day = match read_day(workspace, &date) {
        Some(day) => day,
        // A file that will not parse is replaced: keeping a corrupt day would
        // mean the next append fails forever.
        None => HistoryDay {
            schema_version: history_schema_version(),
            date: String::new(),
            entries: Vec::new(),
        },
    };
    day.date = date.clone();
    day.entries.push(entry.clone());
    // Sanitize the persisted copy, including older rows when rewriting a day.
    // The editor keeps the original URL for the actual send.
    for item in &mut day.entries {
        item.url = super::protected::history_url(&item.url);
        item.name = super::protected::history_url(&item.name);
    }

    write_day(workspace, &date, &day)
}

/// Writes one day file without the collection document envelope.
///
/// `Workspace::save_json` runs the value through `encode_document`, which stamps
/// the collection schema field; a history file carries its own. The atomic write
/// and its draft recovery are reused, so the file still cannot be left
/// half-written.
fn write_day(workspace: &Workspace, date: &str, day: &HistoryDay) -> Result<(), WorkspaceError> {
    let mut bytes = serde_json::to_vec_pretty(day).map_err(|error| {
        WorkspaceError::Schema(crate::model::SchemaError::Malformed(error.to_string()))
    })?;
    bytes.push(b'\n');
    crate::storage::atomic::write_with_draft(&workspace.resolve(&day_path(date)), &bytes)?;
    Ok(())
}

/// Every entry on disk, newest first, pruned to the retention limits.
///
/// Reads every day file: this is the path a "load all history" view takes, and
/// it is called once when the panel opens rather than per entry.
pub fn load_all(workspace: &Workspace, now_ms: u64) -> Vec<HistoryEntry> {
    let mut entries = Vec::new();
    for date in day_files(workspace) {
        let Some(day) = read_day(workspace, &date) else {
            // A corrupt day is skipped: history is a convenience, and refusing
            // to show the rest because one file lost a byte is the wrong trade.
            continue;
        };
        entries.extend(day.entries);
    }
    crate::model::history::prune(
        &mut entries,
        now_ms,
        crate::model::history::MAX_ENTRIES,
        crate::model::history::MAX_AGE_MS,
    );
    entries
}

/// Only the most recent day's entries, newest first.
///
/// What the panel reads on launch: enough to show something, cheap enough to do
/// before the first paint.
pub fn load_recent(workspace: &Workspace) -> Vec<HistoryEntry> {
    let Some(date) = day_files(workspace).last().cloned() else {
        return Vec::new();
    };
    let Some(mut day) = read_day(workspace, &date) else {
        return Vec::new();
    };
    day.entries
        .sort_by_key(|entry| std::cmp::Reverse(entry.at_ms));
    day.entries
}

/// The day files present, sorted oldest to newest.
///
/// Sorted by name, which for `YYYY-MM-DD` is also sorted by date — the reason
/// the format is not `DD-MM-YYYY`.
pub fn day_files(workspace: &Workspace) -> Vec<String> {
    let directory = workspace.resolve(Path::new("history"));
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return Vec::new();
    };
    let mut dates: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                path.file_stem()
                    .map(|stem| stem.to_string_lossy().to_string())
            } else {
                None
            }
        })
        .collect();
    dates.sort();
    dates
}

/// Deletes day files older than the retention window.
///
/// Returns the dates removed. Separated from [`load_all`] so a caller can prune
/// on a schedule without also paying for a full read.
pub fn prune_files(workspace: &Workspace, now_ms: u64) -> Vec<String> {
    let oldest = clock::utc_date(now_ms.saturating_sub(crate::model::history::MAX_AGE_MS));
    let mut removed = Vec::new();
    for date in day_files(workspace) {
        // `YYYY-MM-DD` sorts lexicographically in date order, so a string
        // comparison is a date comparison.
        if date.as_str() < oldest.as_str() {
            let path = workspace.resolve(&day_path(&date));
            if std::fs::remove_file(path).is_ok() {
                removed.push(date);
            }
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_workspace(tag: &str) -> Workspace {
        let root =
            std::env::temp_dir().join(format!("apiclient_hist_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        Workspace::open(&root).expect("workspace")
    }

    fn entry_at(at_ms: u64, url: &str) -> HistoryEntry {
        HistoryEntry::new("GET", url, at_ms)
    }

    /// 2026-12-03T00:00:00Z
    const DAY_3: u64 = 1_796_256_000_000;
    /// 2026-12-04T00:00:00Z
    const DAY_4: u64 = 1_796_342_400_000;

    #[test]
    fn persisted_history_hides_userinfo_and_encoded_secret_keys() {
        let workspace = temp_workspace("masked");
        let mut entry = entry_at(
            DAY_3,
            "https://u:PRIVATE@api.test/orders?page=4&%74oken=PRIVATE&access_token=PRIVATE#refreshToken=PRIVATE",
        );
        entry.name = entry.url.clone();
        append(&workspace, &entry).unwrap();
        let path = workspace.resolve(&day_path(&clock::utc_date(DAY_3)));
        let document = std::fs::read_to_string(path).unwrap();
        assert!(!document.contains("PRIVATE"));
        assert!(document.contains("page=4"));
        assert!(
            entry.url.contains("PRIVATE"),
            "the caller's request is untouched"
        );
    }

    #[test]
    fn an_appended_entry_is_read_back() {
        let workspace = temp_workspace("append");
        let entry = entry_at(DAY_3 + 1000, "https://api.test/a");

        append(&workspace, &entry).expect("append");

        let loaded = load_all(&workspace, DAY_3 + 2000);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].url, "https://api.test/a");
    }

    #[test]
    fn entries_land_in_the_file_for_their_own_day() {
        let workspace = temp_workspace("days");
        append(&workspace, &entry_at(DAY_3 + 1000, "https://api.test/3")).expect("day 3");
        append(&workspace, &entry_at(DAY_4 + 1000, "https://api.test/4")).expect("day 4");

        let files = day_files(&workspace);
        assert_eq!(files, vec!["2026-12-03", "2026-12-04"]);
    }

    #[test]
    fn loading_all_merges_every_day_newest_first() {
        let workspace = temp_workspace("merge");
        append(&workspace, &entry_at(DAY_3 + 1000, "https://api.test/old")).expect("old");
        append(&workspace, &entry_at(DAY_4 + 1000, "https://api.test/new")).expect("new");

        let loaded = load_all(&workspace, DAY_4 + 2000);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].url, "https://api.test/new", "newest first");
        assert_eq!(loaded[1].url, "https://api.test/old");
    }

    #[test]
    fn loading_recent_reads_only_the_last_day() {
        let workspace = temp_workspace("recent");
        append(&workspace, &entry_at(DAY_3 + 1000, "https://api.test/old")).expect("old");
        append(&workspace, &entry_at(DAY_4 + 1000, "https://api.test/new")).expect("new");

        let recent = load_recent(&workspace);
        assert_eq!(recent.len(), 1, "the panel opens on one day's worth");
        assert_eq!(recent[0].url, "https://api.test/new");
    }

    #[test]
    fn a_corrupt_day_is_skipped_rather_than_fatal() {
        let workspace = temp_workspace("corrupt");
        append(&workspace, &entry_at(DAY_3 + 1000, "https://api.test/ok")).expect("ok");
        // Corrupt the most recent day.
        let path = workspace.resolve(&day_path("2026-12-04"));
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, "{ not json").expect("write");

        let loaded = load_all(&workspace, DAY_4 + 2000);
        assert_eq!(loaded.len(), 1, "the readable day still loads");
        assert_eq!(loaded[0].url, "https://api.test/ok");
    }

    #[test]
    fn an_empty_history_loads_as_nothing() {
        let workspace = temp_workspace("empty");
        assert!(load_all(&workspace, DAY_3).is_empty());
        assert!(load_recent(&workspace).is_empty());
        assert!(day_files(&workspace).is_empty());
    }

    #[test]
    fn old_day_files_are_removed() {
        let workspace = temp_workspace("prune");
        append(&workspace, &entry_at(DAY_3 + 1000, "https://api.test/a")).expect("a");
        append(&workspace, &entry_at(DAY_4 + 1000, "https://api.test/b")).expect("b");

        // "now" is a day 3 far in the future: both files are older than the
        // seven-day window only if the window is smaller than the gap, so use
        // an explicit far-future instant.
        let far_future = DAY_4 + crate::model::history::MAX_AGE_MS + 86_400_000;
        let removed = prune_files(&workspace, far_future);

        assert_eq!(removed, vec!["2026-12-03", "2026-12-04"]);
        assert!(day_files(&workspace).is_empty());
    }

    #[test]
    fn a_day_inside_the_window_is_kept() {
        let workspace = temp_workspace("keep");
        append(&workspace, &entry_at(DAY_4 + 1000, "https://api.test/b")).expect("b");

        let removed = prune_files(&workspace, DAY_4 + 2000);

        assert!(removed.is_empty(), "a fresh day must survive");
        assert_eq!(day_files(&workspace), vec!["2026-12-04"]);
    }

    #[test]
    fn the_stored_document_carries_its_version_and_date() {
        let workspace = temp_workspace("version");
        append(&workspace, &entry_at(DAY_3 + 1000, "https://api.test/a")).expect("append");

        let day = read_day(&workspace, "2026-12-03").expect("load");
        assert_eq!(day.schema_version, 1);
        assert_eq!(day.date, "2026-12-03");
    }
}
