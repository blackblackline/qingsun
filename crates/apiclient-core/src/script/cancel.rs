//! Cooperative cancellation for script execution.
//!
//! The token is shared with the QuickJS interrupt handler, which polls it while
//! the engine is running, so a cancelled script stops at the next interrupt
//! checkpoint instead of running to completion.

// HTTP and every script phase observe the very same request cancellation.
// Keep the script::cancel and script re-exports for existing callers.
pub use crate::http::CancellationToken;
#[cfg(test)]
mod tests {
    use super::CancellationToken;

    #[test]
    fn starts_uncancelled() {
        assert!(!CancellationToken::new().is_cancelled());
    }

    #[test]
    fn cancel_is_visible_through_clones() {
        let token = CancellationToken::new();
        let clone = token.clone();
        clone.cancel();
        assert!(token.is_cancelled());
    }
}
