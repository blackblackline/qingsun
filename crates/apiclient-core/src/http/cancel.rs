//! Cooperative cancellation for in-flight HTTP exchanges.
//!
//! The token is a cloneable handle over one shared flag: the caller keeps a
//! clone and flips it, while the sender polls [`CancellationToken::is_cancelled`]
//! between network steps. No `unsafe`, no thread interception.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A shared, one-way "stop now" flag.
///
/// Cloning is cheap and every clone observes the same flag, so a GUI thread can
/// cancel a request that a worker is still sending. Cancellation is never reset:
/// once cancelled, the token stays cancelled.
#[derive(Clone, Debug, Default)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
}

impl CancellationToken {
    /// Creates a fresh, uncancelled token.
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks the exchange as cancelled. Idempotent and safe to call from any thread.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// Whether [`cancel`](Self::cancel) has been called on any clone.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}
