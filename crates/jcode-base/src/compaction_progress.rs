//! Zero-progress circuit breaker and WorkingState carry for [`CompactionManager`].

use super::CompactionManager;

impl CompactionManager {
    /// Working state to carry verbatim through the next compaction.
    pub fn set_working_state(&mut self, state: jcode_compaction_core::WorkingState) {
        self.working_state = Some(state);
    }

    /// True when the session must hand off to a fresh session instead of
    /// compacting again: `[compaction] max_zero_progress_compactions` applied
    /// compactions in a row with no file edits/writes between them. Unset = off.
    pub fn zero_progress_handoff_required(&self) -> bool {
        self.compaction_config
            .max_zero_progress_compactions
            .is_some_and(|limit| {
                jcode_compaction_core::zero_progress_trips(
                    limit,
                    self.consecutive_zero_progress_compactions,
                )
            })
    }

    /// Book-keeping after any applied compaction.
    pub(super) fn record_compaction_progress(&mut self) {
        self.record_headroom_compaction();
        if self.file_mutations_since_last_compaction == 0 {
            self.consecutive_zero_progress_compactions += 1;
        } else {
            self.consecutive_zero_progress_compactions = 0;
        }
        self.file_mutations_since_last_compaction = 0;
        if self.zero_progress_handoff_required() {
            crate::logging::warn(&format!(
                "[compaction] zero_progress_handoff consecutive={} limit={:?}",
                self.consecutive_zero_progress_compactions,
                self.compaction_config.max_zero_progress_compactions
            ));
        }
    }

    /// Summary text with the current WorkingState block attached.
    pub(super) fn with_working_state(&self, text: String) -> String {
        match &self.working_state {
            Some(state) => state.attach(&text),
            None => text,
        }
    }
}

#[cfg(test)]
#[path = "compaction_progress_tests.rs"]
mod tests;
