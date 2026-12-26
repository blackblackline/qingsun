//! Two-track merge: script results and declarative results for one run.
//!
//! A run is a single HTTP exchange. Everything that can make it a failure lives
//! in [`RunSummary`], and [`RunSummary::passed`] is the only place that decides:
//! a missing response, a script error, or any failing assertion in either track
//! all make the whole run fail. Keeping that rule in one function stops callers
//! from checking only the track they happen to care about.

use crate::model::{Response, TestResult};

/// The complete outcome of one request run.
///
/// `http` is `None` when the request never produced a response (transport error,
/// cancellation), which is a failure regardless of how many assertions passed.
#[derive(Clone, Debug, Default)]
pub struct RunSummary {
    pub http: Option<Response>,
    pub script_error: Option<String>,
    pub script_results: Vec<TestResult>,
    pub declarative_results: Vec<TestResult>,
    pub console: Vec<String>,
}

impl RunSummary {
    /// A run passes only when a response arrived, the scripts raised no error,
    /// and every assertion in both tracks passed.
    pub fn passed(&self) -> bool {
        self.http.is_some()
            && self.script_error.is_none()
            && self.script_results.iter().all(|result| result.passed)
            && self.declarative_results.iter().all(|result| result.passed)
    }

    /// Every assertion result, script track first.
    pub fn all_results(&self) -> Vec<&TestResult> {
        self.script_results
            .iter()
            .chain(self.declarative_results.iter())
            .collect()
    }

    /// `(passed, failed)` counts over both tracks.
    pub fn counts(&self) -> (usize, usize) {
        let results = self.all_results();
        let passed = results.iter().filter(|result| result.passed).count();
        (passed, results.len() - passed)
    }
}
