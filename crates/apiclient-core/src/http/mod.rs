//! HTTP transport and the pre-flight request pipeline.
//!
//! Scope: everything that happens **before and during** a send. Post-response
//! handling (script phase two, assertions, reporting) lives elsewhere.
//!
//! Division of labour:
//!
//! * [`client`] — [`HttpEngine`], [`PreparedRequest`], [`HttpError`]: the wire.
//! * [`pipeline`] — [`prepare_request`], [`ScriptRunner`],
//!   [`RequestRunnerState`]: model -> prepared, with the ordering guarantee.
//! * [`auth`] — [`apply_auth`]: credential injection, before interpolation.
//! * [`cancel`] — [`CancellationToken`]: cooperative cancellation.

pub mod auth;
pub mod cancel;
pub mod client;
pub mod pipeline;

pub use auth::{SecretLookup, apply_auth};
pub use cancel::CancellationToken;
pub use client::{DEFAULT_RESPONSE_LIMIT, HttpEngine, HttpError, PreparedRequest, status_text};
pub use pipeline::{
    DEFAULT_TIMEOUT, RequestRunnerState, ScriptRunner, encode_pairs, prepare_request,
    prepare_request_with_scope, prepare_request_with_secrets,
};
