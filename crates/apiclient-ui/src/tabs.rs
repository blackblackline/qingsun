//! Open-request tabs: persistent editor views, with reversible selection.
//!
//! Project/request UUIDs identify tabs. Indexes are only cached addresses for
//! the model and UI; deleting, renaming, copying or importing never steals a
//! result for a different UUID. Requests are persisted separately by AppState.

use slint::{Model, ModelRc, VecModel};

use crate::ui::{BodyLine, ConsoleItem, HeaderItem, MainWindow, ParamRow, ResultItem, TabInfo};

pub const MAX_TABS: usize = 5;

#[derive(Clone, Debug, PartialEq)]
pub struct TabState {
    pub collection: usize,
    pub request: usize,
    pub collection_id: String,
    pub request_id: String,
    pub scene_key: String,
    pub response_origin: String,
    pub send_details: String,
    pub response_stale: bool,
    /// Which request-editor section was visible.
    pub request_tab: i32,
    /// The last response shown for this request (including an in-flight state).
    pub has_response: bool,
    pub status: i32,
    pub status_text: String,
    pub time_ms: i32,
    pub size_bytes: i32,
    pub response_tab: i32,
    pub body_lines: Vec<BodyLine>,
    pub results: Vec<ResultItem>,
    pub response_headers: Vec<HeaderItem>,
    pub console_items: Vec<ConsoleItem>,
    pub cookie_rows: Vec<ParamRow>,
    pub passed_count: i32,
    pub failed_count: i32,
}

impl TabState {
    pub fn new(collection: usize, request: usize, collection_id: &str, request_id: &str) -> Self {
        Self {
            collection,
            request,
            collection_id: collection_id.to_owned(),
            request_id: request_id.to_owned(),
            scene_key: String::new(),
            response_origin: String::new(),
            send_details: String::new(),
            response_stale: false,
            request_tab: 0,
            has_response: false,
            status: 200,
            status_text: String::new(),
            time_ms: 0,
            size_bytes: 0,
            response_tab: 0,
            body_lines: Vec::new(),
            results: Vec::new(),
            response_headers: Vec::new(),
            console_items: Vec::new(),
            cookie_rows: Vec::new(),
            passed_count: 0,
            failed_count: 0,
        }
    }

    pub fn capture_from(
        window: &MainWindow,
        collection: usize,
        collection_id: &str,
        request: usize,
        request_id: &str,
    ) -> Self {
        Self {
            collection,
            request,
            collection_id: collection_id.to_owned(),
            request_id: request_id.to_owned(),
            scene_key: String::new(),
            response_origin: window.get_response_origin().to_string(),
            send_details: window.get_send_details().to_string(),
            response_stale: window.get_response_stale(),
            request_tab: window.get_request_tab(),
            has_response: window.get_has_response(),
            status: window.get_response_status(),
            status_text: window.get_response_status_text().to_string(),
            time_ms: window.get_response_time(),
            size_bytes: window.get_response_size(),
            response_tab: window.get_response_tab(),
            body_lines: clone_model(&window.get_body_lines()),
            results: clone_model(&window.get_results()),
            response_headers: clone_model(&window.get_response_headers()),
            console_items: clone_model(&window.get_console_items()),
            cookie_rows: clone_model(&window.get_cookie_rows()),
            passed_count: window.get_passed_count(),
            failed_count: window.get_failed_count(),
        }
    }

    pub fn restore_into(&self, window: &MainWindow) {
        window.set_response_origin(self.response_origin.as_str().into());
        window.set_send_details(self.send_details.as_str().into());
        window.set_response_stale(self.response_stale);
        window.set_request_tab(self.request_tab);
        window.set_has_response(self.has_response);
        window.set_response_status(self.status);
        window.set_response_status_text(self.status_text.as_str().into());
        window.set_response_time(self.time_ms);
        window.set_response_size(self.size_bytes);
        window.set_response_tab(self.response_tab);
        window.set_body_lines(model_of(&self.body_lines));
        window.set_results(model_of(&self.results));
        window.set_response_headers(model_of(&self.response_headers));
        window.set_console_items(model_of(&self.console_items));
        window.set_cookie_rows(model_of(&self.cookie_rows));
        window.set_passed_count(self.passed_count);
        window.set_failed_count(self.failed_count);
    }
}

pub fn clone_model<T: Clone + 'static>(model: &ModelRc<T>) -> Vec<T> {
    (0..model.row_count())
        .filter_map(|index| model.row_data(index))
        .collect()
}

pub fn model_of<T: Clone + 'static>(rows: &[T]) -> ModelRc<T> {
    ModelRc::new(VecModel::from(rows.to_vec()))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TabSet {
    tabs: Vec<TabState>,
    /// `None` only when every open tab was explicitly closed. A newly opened
    /// workspace tab always makes one tab active.
    active: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenOutcome {
    Added,
    Activated,
    AtLimit,
}

impl TabSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub fn tabs(&self) -> &[TabState] {
        &self.tabs
    }

    pub fn tabs_mut(&mut self) -> &mut Vec<TabState> {
        &mut self.tabs
    }

    pub fn active_index(&self) -> Option<usize> {
        self.active
    }

    pub fn active(&self) -> Option<&TabState> {
        self.active.and_then(|index| self.tabs.get(index))
    }

    pub fn active_mut(&mut self) -> Option<&mut TabState> {
        self.active.and_then(|index| self.tabs.get_mut(index))
    }

    pub fn find_ids(&self, collection_id: &str, request_id: &str) -> Option<usize> {
        self.tabs
            .iter()
            .position(|tab| tab.collection_id == collection_id && tab.request_id == request_id)
    }

    /// Opens a dedicated request view, or reactivates its existing view
    /// without losing its response or selected request-editor section.
    pub fn open(
        &mut self,
        collection: usize,
        request: usize,
        collection_id: &str,
        request_id: &str,
    ) -> OpenOutcome {
        if let Some(index) = self.find_ids(collection_id, request_id) {
            self.active = Some(index);
            return OpenOutcome::Activated;
        }
        if self.tabs.len() >= MAX_TABS {
            return OpenOutcome::AtLimit;
        }
        self.tabs.push(TabState::new(
            collection,
            request,
            collection_id,
            request_id,
        ));
        self.active = Some(self.tabs.len() - 1);
        OpenOutcome::Added
    }

    /// Makes `index` active. Out-of-range indexes are ignored.
    pub fn activate(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.active = Some(index);
        }
    }

    /// Closes by position. The right neighbour wins; otherwise the left one.
    pub fn close(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        self.active = match self.active {
            None => None,
            Some(_) if self.tabs.is_empty() => None,
            Some(active) if index < active => Some(active - 1),
            Some(active) if active >= self.tabs.len() => Some(self.tabs.len() - 1),
            Some(active) => Some(active),
        };
    }

    /// Relinks indexes from `(collection_index, request_index, collection_id,
    /// request_id)` for each request in current model order. A deleted UUID is
    /// removed, never clamped onto its neighbour. If that was active, the
    /// nearest surviving view from the old strip takes over. Returns whether
    /// the active identity changed.
    pub fn sync(&mut self, entries: &[(usize, usize, String, String)]) -> bool {
        // Capture the prior active identity before retaining tabs. An explicitly
        // empty strip stays empty: a refresh is not a reason to reopen a tab.
        let previous = self.active().map(TabState::id);
        let previous_open: std::collections::HashSet<_> =
            self.tabs.iter().map(TabState::id).collect();
        // Which surviving view should take over if the active one is deleted:
        // the next one to the right, else the one immediately to the left.
        let successor = self.active.and_then(|old| {
            self.tabs
                .iter()
                .enumerate()
                .filter(|(_, tab)| previous_open.contains(&tab.id()))
                .filter_map(|(index, tab)| {
                    if index > old {
                        Some((index - old, tab.id()))
                    } else if index < old {
                        Some((old - index + self.tabs.len(), tab.id()))
                    } else {
                        None
                    }
                })
                .min_by_key(|(distance, _)| *distance)
                .map(|(_, id)| id)
        });
        self.tabs.retain_mut(|tab| {
            let Some((collection, request, _, _)) = entries
                .iter()
                .find(|(_, _, cid, rid)| cid == &tab.collection_id && rid == &tab.request_id)
            else {
                return false;
            };
            tab.collection = *collection;
            tab.request = *request;
            true
        });
        self.active = previous
            .as_ref()
            .and_then(|(project, request)| self.find_ids(project, request))
            .or_else(|| successor.and_then(|(project, request)| self.find_ids(&project, &request)))
            .or_else(|| (previous.is_some() && !self.tabs.is_empty()).then_some(0));
        self.active().map(TabState::id) != previous
    }

    pub fn view_rows(&self, names: &[String]) -> Vec<TabInfo> {
        self.tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| TabInfo {
                title: names
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| format!("#{}", tab.request + 1))
                    .into(),
                active: self.active == Some(index),
                index: index as i32,
            })
            .collect()
    }
}

impl TabState {
    fn id(&self) -> (String, String) {
        (self.collection_id.clone(), self.request_id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(set: &mut TabSet, collection: usize, request: usize) -> OpenOutcome {
        set.open(
            collection,
            request,
            &format!("c{collection}"),
            &format!("r{request}"),
        )
    }

    fn three() -> TabSet {
        let mut set = TabSet::new();
        for request in 0..3 {
            assert_eq!(add(&mut set, 0, request), OpenOutcome::Added);
        }
        set
    }

    fn ids(set: &TabSet) -> Vec<(String, String)> {
        set.tabs()
            .iter()
            .map(|tab| (tab.collection_id.clone(), tab.request_id.clone()))
            .collect()
    }

    fn entry(
        collection: usize,
        request: usize,
        cid: &str,
        rid: &str,
    ) -> (usize, usize, String, String) {
        (collection, request, cid.into(), rid.into())
    }

    fn pair(collection: &str, request: &str) -> (String, String) {
        (collection.into(), request.into())
    }

    #[test]
    fn opening_an_open_request_keeps_its_data_and_activates_it() {
        let mut set = three();
        set.tabs[1].has_response = true;
        set.tabs[1].response_tab = 2;
        assert_eq!(add(&mut set, 0, 1), OpenOutcome::Activated);
        assert_eq!(set.len(), 3);
        assert_eq!(set.active_index(), Some(1));
        assert!(set.active().unwrap().has_response);
        assert_eq!(set.active().unwrap().response_tab, 2);
        // A copy of the project with the same request name does not collide.
        assert_eq!(set.open(1, 1, "copy", "r1"), OpenOutcome::Added);
        assert_eq!(set.active_index(), Some(3));
    }

    #[test]
    fn a_sixth_tab_is_refused_and_nothing_is_evicted() {
        let mut set = three();
        add(&mut set, 0, 3);
        add(&mut set, 0, 4);
        set.activate(0);
        set.tabs[0].request_id = "sentinel".into();
        assert_eq!(add(&mut set, 0, 5), OpenOutcome::AtLimit);
        assert_eq!(set.len(), MAX_TABS);
        assert_eq!(set.active_index(), Some(0));
        assert_eq!(set.active().unwrap().request_id, "sentinel");
        assert_eq!(
            set.tabs().iter().map(|t| t.request).collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4]
        );
    }

    #[test]
    fn closing_the_active_tab_activates_the_right_neighbour_then_the_left() {
        let mut set = three();
        set.activate(1);
        set.close(1);
        assert_eq!(set.active().map(|t| t.request), Some(2));
        set.close(1);
        assert_eq!(set.active().map(|t| t.request), Some(0));
        set.close(0);
        assert!(set.is_empty());
        assert_eq!(set.active_index(), None);
    }

    #[test]
    fn closing_a_tab_left_of_the_active_keeps_the_same_active_request() {
        let mut set = three();
        set.activate(2);
        set.close(0);
        assert_eq!(set.active().map(|t| t.request), Some(2));
        assert_eq!(set.active_index(), Some(1));
    }

    #[test]
    fn closing_a_tab_right_of_the_active_leaves_the_active_alone() {
        let mut set = three();
        set.activate(0);
        set.close(2);
        assert_eq!(set.active().map(|t| t.request), Some(0));
        assert_eq!(set.active_index(), Some(0));
    }

    #[test]
    fn removing_an_unopened_request_does_not_steal_results() {
        let mut set = three();
        set.activate(2);
        set.active_mut().unwrap().has_response = true;
        // r1 was deleted; c1 moved to the front and r2 changed relative order.
        assert!(!set.sync(&[
            entry(0, 0, "c1", "r0"),
            entry(0, 1, "c0", "r2"),
            entry(0, 2, "c0", "r0"),
        ]));
        assert_eq!(ids(&set), vec![pair("c0", "r0"), pair("c0", "r2")]);
        assert_eq!(set.active().unwrap().request, 1);
        assert_eq!(set.tabs()[1].request, 1);
        assert!(set.tabs()[1].has_response);
        assert_eq!(set.len(), 2);
    }

    #[test]
    fn removing_the_active_request_selects_a_surviving_view_instead_of_a_replacement() {
        let mut set = three();
        set.activate(1);
        set.tabs[0].response_tab = 1;
        set.tabs[2].response_tab = 3;
        assert!(set.sync(&[
            entry(0, 0, "c0", "r0"),
            entry(0, 1, "c0", "replacement"),
            entry(0, 2, "c0", "r2"),
        ]));
        assert_eq!(ids(&set), vec![pair("c0", "r0"), pair("c0", "r2")]);
        assert_eq!(set.active_index(), Some(1));
        set.close(1);
        assert_eq!(set.active_index(), Some(0));
        assert_eq!(set.active().unwrap().response_tab, 1);
        assert!(set.sync(&[]));
        assert!(set.is_empty());
        assert_eq!(set.active_index(), None);
        assert_eq!(add(&mut set, 0, 0), OpenOutcome::Added);
        assert_eq!(set.active_index(), Some(0));
    }

    #[test]
    fn project_copies_keep_their_own_views_and_copies_can_reactivate_moved_tabs() {
        let mut set = three();
        add(&mut set, 1, 0);
        set.activate(0);
        let entries = vec![
            entry(0, 0, "copy", "r0"),
            entry(1, 0, "c0", "r0"),
            entry(1, 1, "c0", "r1"),
            entry(1, 2, "c0", "r2"),
            entry(2, 0, "c1", "r0"),
        ];
        assert!(
            !set.sync(&entries),
            "the active request survived, only its index moved"
        );
        assert_eq!(ids(&set)[0], pair("c0", "r0"));
        assert_eq!(ids(&set).last(), Some(&pair("c1", "r0")));
        assert_eq!(set.active().unwrap().collection, 1, "c0 is now at index 1");
        assert_eq!(set.active().unwrap().request, 0);
        assert!(!set.sync(&entries));
    }

    #[test]
    fn view_rows_marks_exactly_the_active_tab() {
        let set = three();
        let rows = set.view_rows(&["a".into(), "b".into(), "c".into()]);
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows.iter().map(|row| row.active).collect::<Vec<_>>(),
            vec![false, false, true]
        );
        assert_eq!(rows[1].title.as_str(), "b");
        assert_eq!(rows[2].index, 2);
    }
}
