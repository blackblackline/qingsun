//! Sequential collection runner (Task 16).
//!
//! Executes every request in a collection, top to bottom, in one pass:
//! each request goes through the same prepare → send → post-response →
//! assertions chain a single send uses ([`crate::runner::execute`]). Requests
//! run strictly one at a time — no concurrency — and a failure records and
//! continues, unless the caller asked for stop-on-error.
//!
//! Variable state flows forward: the scope stack starts from the active
//! environment, and every request's scripts may write values the following
//! requests interpolate. That is the documented Postman behaviour and the
//! reason the runner exists as a loop rather than N independent sends.

use apiclient_core::assertion::RunSummary;
use apiclient_core::http::CancellationToken;
use apiclient_core::model::Collection;
use apiclient_core::variable::{Scope, ScopeStack};

use crate::runner::{Engines, SendJob};

/// Options for one collection run.
#[derive(Clone, Debug)]
pub struct RunOptions {
    /// Stop at the first request whose summary does not pass.
    pub stop_on_error: bool,
    /// Cancel everything still queued or in flight.
    pub cancel: CancellationToken,
    /// Variables to apply per round, for a data-driven run.
    ///
    /// `None` runs the collection once with no overrides. `Some` runs it once
    /// per round, with that round's values laid over the environment — the
    /// documented way to exercise one request against many inputs.
    pub data_file: Option<apiclient_core::runner::DataFile>,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            stop_on_error: false,
            cancel: CancellationToken::new(),
            data_file: None,
        }
    }
}

/// One finished request inside a collection run.
#[derive(Clone, Debug)]
pub struct RequestOutcome {
    /// Position in the collection's visible-request order.
    pub index: usize,
    pub name: String,
    pub summary: RunSummary,
}

impl RequestOutcome {
    /// `true` when the request itself passed (see [`RunSummary::passed`]).
    pub fn passed(&self) -> bool {
        self.summary.passed()
    }
}

/// The whole collection run's result.
#[derive(Clone, Debug, Default)]
pub struct CollectionRunResult {
    pub outcomes: Vec<RequestOutcome>,
    /// `Some(reason)` when the run stopped early (stop-on-error or cancel).
    pub stopped_early: Option<String>,
}

impl CollectionRunResult {
    /// `(passed, total)` over the executed requests.
    pub fn counts(&self) -> (usize, usize) {
        let passed = self.outcomes.iter().filter(|o| o.passed()).count();
        (passed, self.outcomes.len())
    }
}

/// Runs every visible request in `collection`, in order.
///
/// `base_scopes` seeds the stack (environment + collection variables); the
/// runner threads one shared stack through the whole run so a script's
/// variable writes reach the requests that follow it.
pub fn run_collection(
    engines: &Engines,
    collection: &Collection,
    base_scopes: &ScopeStack,
    secrets: crate::runner::SecretResolver<'_>,
    options: &RunOptions,
) -> CollectionRunResult {
    // A data file turns one pass into N: the same collection runs once per row,
    // with that row's values laid over the environment. The rounds are reported
    // as one result so the panel shows one run, not N unrelated ones.
    let Some(data_file) = &options.data_file else {
        return run_once(engines, collection, base_scopes, secrets, options);
    };

    let mut combined = CollectionRunResult::default();
    let mut offset = 0usize;
    for round in 0..data_file.round_count() {
        if options.cancel.is_cancelled() {
            combined.stopped_early = Some("已取消".to_string());
            break;
        }

        // The round's values go on top of the environment, so a file can
        // override `host` per row without duplicating the whole environment.
        let mut scopes = base_scopes.clone();
        for (name, value) in data_file.round_variables(round) {
            scopes.set(Scope::Environment, name, value);
        }

        let outcome = run_once(engines, collection, &scopes, secrets, options);
        for mut row in outcome.outcomes {
            // Rounds are numbered continuously so the panel does not repeat 1..N
            // once per round.
            row.index = offset;
            offset += 1;
            combined.outcomes.push(row);
        }
        if let Some(reason) = outcome.stopped_early {
            combined.stopped_early = Some(reason);
            break;
        }
    }
    combined
}

/// One pass over the collection, in order.
fn run_once(
    engines: &Engines,
    collection: &Collection,
    base_scopes: &ScopeStack,
    secrets: crate::runner::SecretResolver<'_>,
    options: &RunOptions,
) -> CollectionRunResult {
    let mut result = CollectionRunResult::default();
    let mut scopes = base_scopes.clone();

    // Every request in tree order, folders included. The previous walk skipped
    // folders, so a request inside one was invisible to the runner while the
    // sidebar showed it — the two orders now come from the same function.
    for (index, request) in apiclient_core::model::all_requests(collection)
        .into_iter()
        .enumerate()
    {
        if options.cancel.is_cancelled() {
            result.stopped_early = Some("已取消".to_string());
            break;
        }

        // The chain that request sits in, so an `inherit` auth resolves against
        // its own folder rather than the collection alone.
        let folders: Vec<apiclient_core::model::Folder> =
            apiclient_core::model::folder_chain_for(collection, request.id)
                .into_iter()
                .cloned()
                .collect();

        let job = SendJob {
            request: request.clone(),
            collection_script: collection.pre_request_script.clone(),
            collection: Some(collection.clone()),
            folders,
            scopes: scopes.clone(),
            cancel: options.cancel.clone(),
        };
        let (summary, post_run_scopes) = crate::runner::execute_with_state(engines, job, secrets);
        // Thread the post-run stack into the next request: a `pm.environment.set`
        // in request 1 is visible to request 2's interpolation.
        scopes = post_run_scopes;

        let passed = summary.passed();
        result.outcomes.push(RequestOutcome {
            index,
            name: request.name.clone(),
            summary,
        });

        if !passed && options.stop_on_error {
            result.stopped_early = Some(format!("「{}」未通过，按遇错停止策略结束", request.name));
            break;
        }
    }
    result
}
