//! Painting a finished run into the response pane.
//!
//! The response is first reduced to a plain [`ResponseSnapshot`]. That keeps
//! rendering independent of *where* the result should land: the active window
//! applies it directly, while a background tab stores the same snapshot and
//! restores it when the user switches back. A late response can therefore
//! never overwrite a different request's editor.

use slint::SharedString;

use crate::ui::{BodyLine, ConsoleItem, HeaderItem, MainWindow, ParamRow, ResultItem};

use crate::highlight::{detect, highlight};

pub fn decide_tab(summary: &apiclient_core::assertion::RunSummary) -> i32 {
    let (_, failed) = summary.counts();
    if failed > 0 { 2 } else { 0 }
}

/// Everything the response pane shows, detached from the window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResponseSnapshot {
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

impl ResponseSnapshot {
    /// Converts a finished run into the exact rows the pane displays.
    pub fn from_summary(summary: &apiclient_core::assertion::RunSummary) -> Self {
        let mut snapshot = Self {
            response_tab: decide_tab(summary),
            ..Self::default()
        };
        match &summary.http {
            Some(response) => {
                snapshot.has_response = true;
                snapshot.status = response.status as i32;
                snapshot.status_text = response.status_text.clone();
                snapshot.time_ms = response.elapsed_ms as i32;
                snapshot.size_bytes = response.size_bytes as i32;

                let body_text = if response.body_text.trim().is_empty() {
                    String::new()
                } else {
                    response.body_text.clone()
                };
                let content_type = response
                    .headers
                    .iter()
                    .find(|header| header.key.eq_ignore_ascii_case("content-type"))
                    .map(|header| header.value.as_str());
                snapshot.body_lines = highlight(&body_text, detect(&body_text, content_type));
                snapshot.response_headers = response
                    .headers
                    .iter()
                    .map(|header| HeaderItem {
                        key: header.key.as_str().into(),
                        value: header.value.as_str().into(),
                    })
                    .collect();
                snapshot.cookie_rows = crate::panels::cookies_panel::cookie_rows(response);
            }
            None => {
                snapshot.has_response = true;
                snapshot.status = 0;
                snapshot.status_text = "请求失败".into();
            }
        }

        snapshot.results = summary
            .all_results()
            .into_iter()
            .map(|result| ResultItem {
                name: result.name.as_str().into(),
                passed: result.passed,
                detail: result.error.clone().unwrap_or_else(|| "通过".into()).into(),
            })
            .collect();

        snapshot.console_items = summary
            .console
            .iter()
            .map(|line| ConsoleItem {
                text: line.as_str().into(),
                level: 0,
            })
            .collect();
        if let Some(error) = &summary.script_error {
            let mut items = vec![ConsoleItem {
                text: error.as_str().into(),
                level: 2,
            }];
            items.extend(summary.console.iter().map(|line| ConsoleItem {
                text: line.as_str().into(),
                level: 0,
            }));
            snapshot.console_items = items;
        }

        let (passed, failed) = summary.counts();
        snapshot.passed_count = passed as i32;
        snapshot.failed_count = failed as i32;
        snapshot
    }

    /// Writes the snapshot to the window properties.
    pub fn apply_to(&self, window: &MainWindow) {
        window.set_has_response(self.has_response);
        window.set_response_status(self.status);
        window.set_response_status_text(SharedString::from(self.status_text.as_str()));
        window.set_response_time(self.time_ms);
        window.set_response_size(self.size_bytes);
        window.set_response_tab(self.response_tab);
        window.set_body_lines(crate::tabs::model_of(&self.body_lines));
        window.set_results(crate::tabs::model_of(&self.results));
        window.set_response_headers(crate::tabs::model_of(&self.response_headers));
        window.set_console_items(crate::tabs::model_of(&self.console_items));
        window.set_cookie_rows(crate::tabs::model_of(&self.cookie_rows));
        window.set_passed_count(self.passed_count);
        window.set_failed_count(self.failed_count);
    }
}

impl ResponseSnapshot {
    /// Writes the response fields into one open tab (without touching its
    /// request-editor section). Returns false when the tab is no longer open.
    pub fn store_in(
        &self,
        tab_set: &mut crate::tabs::TabSet,
        collection_id: &str,
        request_id: &str,
    ) -> bool {
        let Some(index) = tab_set.find_ids(collection_id, request_id) else {
            return false;
        };
        let Some(tab) = tab_set.tabs_mut().get_mut(index) else {
            return false;
        };
        tab.has_response = self.has_response;
        tab.status = self.status;
        tab.status_text = self.status_text.clone();
        tab.time_ms = self.time_ms;
        tab.size_bytes = self.size_bytes;
        tab.response_tab = self.response_tab;
        tab.body_lines = self.body_lines.clone();
        tab.results = self.results.clone();
        tab.response_headers = self.response_headers.clone();
        tab.console_items = self.console_items.clone();
        tab.cookie_rows = self.cookie_rows.clone();
        tab.passed_count = self.passed_count;
        tab.failed_count = self.failed_count;
        true
    }
}

pub fn paint(window: &MainWindow, summary: &apiclient_core::assertion::RunSummary) {
    // The request is over: the button stops spinning and accepts clicks again.
    window.set_sending(false);
    // A single request replaces the collection run panel, so the two never
    // occupy the same area.
    window.set_run_panel_open(false);
    ResponseSnapshot::from_summary(summary).apply_to(window);
}

pub fn clear_response(window: &MainWindow) {
    window.set_has_response(false);
    window.set_response_status(200);
    window.set_response_status_text("".into());
    window.set_response_time(0);
    window.set_response_size(0);
    window.set_response_tab(0);
    window.set_results(slint::ModelRc::new(slint::VecModel::<ResultItem>::default()));
    window.set_body_lines(slint::ModelRc::new(slint::VecModel::<BodyLine>::default()));
    window.set_response_headers(slint::ModelRc::new(slint::VecModel::<HeaderItem>::default()));
    window.set_cookie_rows(slint::ModelRc::new(
        slint::VecModel::<crate::ui::ParamRow>::default(),
    ));
    window.set_console_items(slint::ModelRc::new(
        slint::VecModel::<ConsoleItem>::default(),
    ));
    window.set_passed_count(0);
    window.set_failed_count(0);
    window.set_run_panel_open(false);
}
