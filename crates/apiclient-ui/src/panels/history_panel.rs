//! The history panel's pure functions: rows for display, and replay lookup.
//!
//! Replay is the reason history exists. A row that cannot take the user back to
//! the request it describes is a log line, so the lookup is explicit about its
//! three outcomes rather than collapsing them:
//!
//! - the request still exists → select it
//! - the request was deleted → fill the editor from the metadata, so the send
//!   can still be repeated by hand
//! - the entry was a bare send → same as deleted, since there was never a saved
//!   request to select

use apiclient_core::model::HistoryEntry;
use slint::SharedString;

use crate::ui::ParamRow;

/// What a replay should do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Replay {
    /// Select this collection and request index.
    Select { collection: usize, request: usize },
    /// The request is gone: fill the URL bar and say so.
    Fill { method: String, url: String },
}

/// The rows the panel shows, newest first.
pub fn history_rows(entries: &[HistoryEntry]) -> Vec<ParamRow> {
    entries
        .iter()
        .map(|entry| ParamRow {
            // The time is the left column so the list reads chronologically
            // even when two entries share a url.
            key: SharedString::from(format_time(entry.at_ms)),
            value: SharedString::from(format_summary(entry)),
            enabled: entry.answered(),
        })
        .collect()
}

/// `HH:MM:SS` in UTC.
///
/// No timezone conversion: the project has no timezone data, and a wrong-by-a-
/// few-hours local time is worse than an explicit UTC one.
pub fn format_time(at_ms: u64) -> String {
    let seconds = (at_ms / 1000) % 86_400;
    let hour = seconds / 3_600;
    let minute = (seconds % 3_600) / 60;
    let second = seconds % 60;
    format!("{hour:02}:{minute:02}:{second:02}")
}

/// `METHOD url → status (ms)` on one line.
pub fn format_summary(entry: &HistoryEntry) -> String {
    let status = match entry.status {
        Some(status) => format!("{status}"),
        None => "失败".to_string(),
    };
    let timing = entry
        .elapsed_ms
        .map(|elapsed| format!(" ({elapsed} ms)"))
        .unwrap_or_default();
    format!("{} {} → {status}{timing}", entry.method, entry.url)
}

/// Finds where `entry` points, in the collections the caller holds.
///
/// `collections` is `(id, request ids in sidebar order)` so this module needs no
/// knowledge of the tree: the caller has already flattened it.
pub fn replay(entry: &HistoryEntry, collections: &[(uuid::Uuid, Vec<uuid::Uuid>)]) -> Replay {
    if let (Some(collection_id), Some(request_id)) = (entry.collection_id, entry.request_id) {
        for (collection_index, (id, requests)) in collections.iter().enumerate() {
            if *id != collection_id {
                continue;
            }
            if let Some(request_index) = requests
                .iter()
                .position(|candidate| *candidate == request_id)
            {
                return Replay::Select {
                    collection: collection_index,
                    request: request_index,
                };
            }
        }
    }

    // Either the request was never saved or it has been deleted. Filling the
    // editor still lets the user repeat the send, which is the point of replay.
    Replay::Fill {
        method: entry.method.clone(),
        url: entry.url.clone(),
    }
}

/// Connects the history panel.
///
/// `refresh` repaints the sidebar and the editor after a replay, because a
/// replay can change which collection and request are selected.
pub type HistoryRefresh = std::rc::Rc<dyn Fn(&crate::ui::MainWindow, &crate::state::AppState)>;

pub fn connect(
    window: &crate::ui::MainWindow,
    app: &std::rc::Rc<std::cell::RefCell<crate::state::AppState>>,
    refresh: HistoryRefresh,
) {
    use slint::ComponentHandle;

    // The entries the panel is showing, so a click maps back to one of them
    // rather than to a row index the view happened to send.
    let shown: std::rc::Rc<std::cell::RefCell<Vec<apiclient_core::model::HistoryEntry>>> =
        std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));

    {
        let weak = window.as_weak();
        let app = app.clone();
        let shown = shown.clone();
        window.on_history_opened(move || {
            let Some(window) = weak.upgrade() else { return };
            let borrow = app.borrow();
            let now = apiclient_core::storage::now_ms();
            // Prune on open rather than on a schedule: opening the panel is the
            // only moment the user is looking at history, so it is the natural
            // time to drop what has expired.
            borrow.prune_history(now);
            let entries = borrow.history(now);
            window.set_history_rows(slint::ModelRc::new(slint::VecModel::from(history_rows(
                &entries,
            ))));
            // The note starts empty: it is only used to explain a replay whose
            // request is gone.
            window.set_history_note("".into());
            *shown.borrow_mut() = entries;
            window.set_history_open(true);
        });
    }
    {
        let weak = window.as_weak();
        window.on_history_closed(move || {
            let Some(window) = weak.upgrade() else { return };
            window.set_history_open(false);
        });
    }
    {
        let weak = window.as_weak();
        let app = app.clone();
        let shown = shown.clone();
        let refresh = refresh.clone();
        window.on_history_replayed(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let Some(entry) = shown.borrow().get(index as usize).cloned() else {
                return;
            };

            // Flatten the tree once: the resolver only needs ids and order.
            let borrow = app.borrow();
            let flattened: Vec<(uuid::Uuid, Vec<uuid::Uuid>)> = borrow
                .collections
                .iter()
                .map(|collection| {
                    let requests = collection
                        .items
                        .iter()
                        .filter_map(|item| match item {
                            apiclient_core::model::CollectionItem::Request(request) => {
                                Some(request.id)
                            }
                            apiclient_core::model::CollectionItem::Folder(_) => None,
                        })
                        .collect();
                    (collection.id, requests)
                })
                .collect();
            drop(borrow);

            match replay(&entry, &flattened) {
                Replay::Select {
                    collection,
                    request,
                } => {
                    window.set_selected_collection(collection as i32);
                    window.set_selected_request(request as i32);
                    window.set_history_note("已定位到该请求；发送前会先清空当前响应".into());
                }
                Replay::Fill { method, url } => {
                    // The request is gone, so the editor is filled from the
                    // metadata: the send can still be repeated by hand.
                    window.set_method(method.into());
                    window.set_url(url.into());
                    window.set_history_note("原请求已不存在，已按历史填回方法与 URL".into());
                }
            }
            window.set_history_open(false);
            refresh(&window, &app.borrow());
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn entry() -> HistoryEntry {
        let mut entry = HistoryEntry::new("GET", "https://api.test/users", 1_796_256_000_000);
        entry.status = Some(200);
        entry.elapsed_ms = Some(42);
        entry
    }

    #[test]
    fn a_time_is_rendered_as_utc_hh_mm_ss() {
        // 2026-12-03T00:00:00Z
        assert_eq!(format_time(1_796_256_000_000), "00:00:00");
        // One hour, two minutes, three seconds later.
        assert_eq!(format_time(1_796_256_000_000 + 3_723_000), "01:02:03");
    }

    #[test]
    fn a_summary_names_the_method_url_and_status() {
        let text = format_summary(&entry());
        assert!(text.contains("GET"));
        assert!(text.contains("https://api.test/users"));
        assert!(text.contains("200"));
        assert!(text.contains("42 ms"));
    }

    #[test]
    fn a_failed_entry_says_so_instead_of_showing_a_blank_status() {
        let mut entry = entry();
        entry.status = None;
        assert!(format_summary(&entry).contains("失败"));
    }

    #[test]
    fn rows_are_disabled_for_a_failed_entry() {
        // The `enabled` flag doubles as "did this produce a response", which the
        // panel uses to dim a failure.
        let mut failed = entry();
        failed.status = None;
        let rows = history_rows(&[entry(), failed]);
        assert!(rows[0].enabled);
        assert!(!rows[1].enabled);
    }

    #[test]
    fn replaying_an_existing_request_selects_it() {
        let collection = Uuid::new_v4();
        let request = Uuid::new_v4();
        let mut entry = entry();
        entry.collection_id = Some(collection);
        entry.request_id = Some(request);

        let found = replay(
            &entry,
            &[
                (Uuid::new_v4(), vec![]),
                (collection, vec![Uuid::new_v4(), request]),
            ],
        );

        assert_eq!(
            found,
            Replay::Select {
                collection: 1,
                request: 1
            }
        );
    }

    #[test]
    fn replaying_a_deleted_request_falls_back_to_filling_the_editor() {
        let collection = Uuid::new_v4();
        let mut entry = entry();
        entry.collection_id = Some(collection);
        entry.request_id = Some(Uuid::new_v4());

        let found = replay(&entry, &[(collection, vec![Uuid::new_v4()])]);

        assert!(matches!(found, Replay::Fill { .. }));
        let Replay::Fill { method, url } = found else {
            unreachable!()
        };
        assert_eq!(method, "GET");
        assert_eq!(url, "https://api.test/users");
    }

    #[test]
    fn replaying_a_bare_send_fills_the_editor() {
        // A request that was never saved has no ids at all.
        let entry = entry();
        let found = replay(&entry, &[]);
        assert!(matches!(found, Replay::Fill { .. }));
    }

    #[test]
    fn replaying_a_saved_request_from_a_deleted_collection_fills_the_editor() {
        let mut entry = entry();
        entry.collection_id = Some(Uuid::new_v4());
        entry.request_id = Some(Uuid::new_v4());

        let found = replay(&entry, &[(Uuid::new_v4(), vec![Uuid::new_v4()])]);

        assert!(matches!(found, Replay::Fill { .. }));
    }

    #[test]
    fn rows_keep_the_order_they_were_given() {
        let mut newer = entry();
        newer.at_ms += 60_000;
        let rows = history_rows(&[newer, entry()]);
        // The store already sorts newest first; the panel must not re-sort.
        assert_eq!(rows[0].key.as_str(), "00:01:00");
        assert_eq!(rows[1].key.as_str(), "00:00:00");
    }
}
