//! The two-click confirmation the sidebar uses for destructive actions.
//!
//! Deleting a request or a collection is irreversible, so it takes two clicks:
//! the first turns the row's action into a confirmation prompt, the second
//! performs it. Any other interaction cancels the pending state.
//!
//! This is deliberately not a dialog. A modal steals focus, has to be
//! dismissed before anything else can be done, and on a list of rows it hides
//! the very row the user is about to delete. A row that changes its own label
//! keeps the context on screen.
//!
//! The state is one `Option<T>`: what is pending, if anything. Keeping it that
//! small means "exactly one confirmation at a time" is a property of the type
//! rather than something every call site has to remember.

/// Which row is waiting for its second click.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfirmState {
    pending: Option<String>,
}

impl ConfirmState {
    /// Marks `id` as waiting for confirmation, replacing any earlier one.
    ///
    /// Replacing rather than refusing is the behaviour a user expects: having
    /// clicked delete on row A by mistake, clicking delete on row B should mean
    /// B, not silently do nothing.
    pub fn ask(&mut self, id: impl Into<String>) {
        self.pending = Some(id.into());
    }

    /// Whether `id` is the row waiting for confirmation.
    pub fn is_asking(&self, id: &str) -> bool {
        self.pending.as_deref() == Some(id)
    }

    /// Clears the pending state, whatever it was.
    ///
    /// Called after a completed delete, and by any interaction that means the
    /// user changed their mind — selecting another row, switching tabs.
    pub fn clear(&mut self) {
        self.pending = None;
    }

    /// Consumes the confirmation for `id`.
    ///
    /// Returns `true` exactly once per [`ConfirmState::ask`], and only for the
    /// row that was asked about. A delete path calls this and proceeds only on
    /// `true`, so a stray second event on a different row cannot delete it.
    pub fn take(&mut self, id: &str) -> bool {
        if self.is_asking(id) {
            self.pending = None;
            true
        } else {
            false
        }
    }

    /// The id waiting for confirmation, for the view to render.
    pub fn pending(&self) -> Option<&str> {
        self.pending.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asking_marks_the_row_and_nothing_else() {
        let mut confirm = ConfirmState::default();
        confirm.ask("request-1");

        assert!(confirm.is_asking("request-1"));
        assert!(!confirm.is_asking("request-2"));
    }

    #[test]
    fn a_confirmation_is_consumed_exactly_once() {
        let mut confirm = ConfirmState::default();
        confirm.ask("request-1");

        assert!(confirm.take("request-1"), "the first take confirms");
        assert!(
            !confirm.take("request-1"),
            "a second take must not confirm again"
        );
    }

    #[test]
    fn a_take_for_another_row_is_refused() {
        let mut confirm = ConfirmState::default();
        confirm.ask("request-1");

        assert!(!confirm.take("request-2"));
        assert!(
            confirm.is_asking("request-1"),
            "a refused take must not clear the pending row"
        );
    }

    #[test]
    fn clear_cancels_whatever_was_pending() {
        let mut confirm = ConfirmState::default();
        confirm.ask("request-1");
        confirm.clear();

        assert!(!confirm.is_asking("request-1"));
        assert_eq!(confirm.pending(), None);
    }

    #[test]
    fn asking_again_replaces_the_earlier_row() {
        let mut confirm = ConfirmState::default();
        confirm.ask("request-1");
        confirm.ask("request-2");

        assert!(
            !confirm.is_asking("request-1"),
            "only one row is ever pending"
        );
        assert!(confirm.is_asking("request-2"));
    }
}
