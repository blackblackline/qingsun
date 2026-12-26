//! Request history: what was sent, when, and what came back.
//!
//! The model stores **metadata only** — no response body, no request body, no
//! headers, no cookies. Two reasons:
//!
//! 1. **A body is the expensive part.** Keeping 500 responses at up to 10 MB
//!    each turns a history feature into a disk-space problem.
//! 2. **A body is the sensitive part.** A response body routinely carries a
//!    token, a personal record, or an internal URL. Metadata does not.
//!
//! What remains is enough to answer the question history exists for: "what did I
//! send to that endpoint, and did it work?" — method, URL, status, timing, and
//! the collection/request ids needed to reopen it.
//!
//! Retention is a double limit: at most [`MAX_ENTRIES`] entries **and** at most
//! [`MAX_AGE_MS`] old. Either alone fails: a count-only cap keeps a year of
//! stale entries for someone who sends rarely, and an age-only cap lets a busy
//! afternoon grow the file past what a startup read should cost.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// How many entries history keeps.
pub const MAX_ENTRIES: usize = 500;

/// How old an entry may be before it is dropped: seven days.
pub const MAX_AGE_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// One completed request, reduced to what a list needs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    pub id: Uuid,
    /// Unix milliseconds. No chrono dependency: the project stores time as `u64`
    /// everywhere else, and a history timestamp needs no calendar arithmetic
    /// beyond what the panel formats.
    pub at_ms: u64,
    pub method: String,
    pub url: String,
    /// `None` when the request produced no response — a transport failure.
    /// Kept rather than dropped: the failed attempt is what a user is usually
    /// scrolling history to find.
    #[serde(default)]
    pub status: Option<u16>,
    #[serde(default)]
    pub elapsed_ms: Option<u64>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    /// Where the request came from, so the entry can be reopened.
    ///
    /// `None` for a request that was never saved — a bare send still deserves a
    /// history row.
    #[serde(default)]
    pub collection_id: Option<Uuid>,
    #[serde(default)]
    pub request_id: Option<Uuid>,
    /// The request's name at send time, so the list reads as names rather than
    /// urls. Kept even when `request_id` is `None`.
    #[serde(default)]
    pub name: String,
}

impl HistoryEntry {
    /// A row for a request that produced a response.
    pub fn new(method: impl Into<String>, url: impl Into<String>, at_ms: u64) -> Self {
        Self {
            id: Uuid::new_v4(),
            at_ms,
            method: method.into(),
            url: url.into(),
            status: None,
            elapsed_ms: None,
            size_bytes: None,
            collection_id: None,
            request_id: None,
            name: String::new(),
        }
    }

    /// `true` when the exchange produced a response.
    pub fn answered(&self) -> bool {
        self.status.is_some()
    }

    /// The label the list shows: the request name, or the url when the request
    /// was never saved.
    pub fn label(&self) -> &str {
        if self.name.is_empty() {
            &self.url
        } else {
            &self.name
        }
    }
}

/// Drops entries that are too old or beyond the count limit.
///
/// `entries` is sorted newest-first on the way out, so the caller does not have
/// to remember which end "oldest" lives on.
pub fn prune(entries: &mut Vec<HistoryEntry>, now_ms: u64, max_count: usize, max_age_ms: u64) {
    // Age first: a count cap applied to a set that still holds year-old rows
    // would keep the wrong ones.
    entries.retain(|entry| {
        // An entry stamped in the future is kept: it means the clock moved, and
        // discarding the user's history over a clock skew is not a fix.
        entry.at_ms > now_ms.saturating_sub(max_age_ms)
    });

    // Newest first: `Reverse` makes the descending order explicit without a
    // closure clippy would flag.
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.at_ms));
    entries.truncate(max_count);
}

/// `true` when an entry is old enough to be dropped at `now_ms`.
pub fn is_expired(entry: &HistoryEntry, now_ms: u64, max_age_ms: u64) -> bool {
    entry.at_ms <= now_ms.saturating_sub(max_age_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry_at(at_ms: u64) -> HistoryEntry {
        HistoryEntry::new("GET", "https://api.test/x", at_ms)
    }

    #[test]
    fn entries_older_than_the_age_limit_are_dropped() {
        let mut entries = vec![entry_at(1_000), entry_at(100_000)];
        prune(&mut entries, 100_000, MAX_ENTRIES, 50_000);

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].at_ms, 100_000);
    }

    #[test]
    fn entries_beyond_the_count_limit_are_dropped_oldest_first() {
        let mut entries: Vec<HistoryEntry> = (0..600).map(entry_at).collect();
        prune(&mut entries, 600, 500, u64::MAX);

        assert_eq!(entries.len(), 500);
        assert_eq!(entries[0].at_ms, 599, "the newest survives first");
        assert_eq!(
            entries.last().map(|entry| entry.at_ms),
            Some(100),
            "the oldest 100 are dropped"
        );
    }

    #[test]
    fn pruning_sorts_newest_first_even_without_truncation() {
        // A file written out of order — two processes, a clock change — should
        // still come back in the order the list renders.
        let mut entries = vec![entry_at(100), entry_at(300), entry_at(200)];
        prune(&mut entries, 400, MAX_ENTRIES, u64::MAX);

        let order: Vec<u64> = entries.iter().map(|entry| entry.at_ms).collect();
        assert_eq!(order, vec![300, 200, 100]);
    }

    #[test]
    fn an_entry_stamped_in_the_future_is_kept() {
        // A clock skew must not silently wipe history.
        let mut entries = vec![entry_at(1_000_000)];
        prune(&mut entries, 1_000, MAX_ENTRIES, 50_000);
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn an_entry_exactly_at_the_age_boundary_is_expired() {
        let entry = entry_at(50_000);
        assert!(is_expired(&entry, 100_000, 50_000));
        assert!(!is_expired(&entry, 100_000, 50_001));
    }

    #[test]
    fn a_failed_request_is_a_first_class_entry() {
        // The failed attempt is what a user scrolls history to find.
        let entry = entry_at(1);
        assert!(!entry.answered());
        assert_eq!(entry.status, None);
    }

    #[test]
    fn the_label_falls_back_to_the_url_for_an_unsaved_request() {
        let mut entry = entry_at(1);
        assert_eq!(entry.label(), "https://api.test/x");

        entry.name = "列出用户".to_string();
        assert_eq!(entry.label(), "列出用户");
    }

    #[test]
    fn an_entry_round_trips_through_json() {
        let mut entry = entry_at(1_700_000_000_000);
        entry.status = Some(200);
        entry.elapsed_ms = Some(42);
        entry.size_bytes = Some(79);
        entry.collection_id = Some(Uuid::nil());
        entry.request_id = Some(Uuid::nil());
        entry.name = "列出用户".to_string();

        let text = serde_json::to_string(&entry).expect("serialise");
        let back: HistoryEntry = serde_json::from_str(&text).expect("deserialise");
        assert_eq!(back, entry);
    }

    #[test]
    fn a_minimal_entry_deserialises_without_the_optional_fields() {
        // A file written by an earlier build, or hand-edited, must not be fatal.
        let text = r#"{
            "id": "00000000-0000-0000-0000-000000000000",
            "atMs": 1,
            "method": "GET",
            "url": "https://api.test/x"
        }"#;
        let entry: HistoryEntry = serde_json::from_str(text).expect("deserialise");
        assert_eq!(entry.status, None);
        assert!(entry.name.is_empty());
    }

    #[test]
    fn the_default_limits_are_the_documented_ones() {
        assert_eq!(MAX_ENTRIES, 500);
        assert_eq!(MAX_AGE_MS, 7 * 24 * 60 * 60 * 1000);
    }

    #[test]
    fn pruning_an_empty_history_is_a_no_op() {
        let mut entries: Vec<HistoryEntry> = Vec::new();
        prune(&mut entries, 1000, MAX_ENTRIES, MAX_AGE_MS);
        assert!(entries.is_empty());
    }
}
