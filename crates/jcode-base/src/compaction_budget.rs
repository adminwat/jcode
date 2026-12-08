use super::*;

impl CompactionManager {
    pub(super) fn active_message_chars_with(&self, all_messages: &[Message]) -> usize {
        // Recompute from history when the cache is stale, or when the
        // display-side turn estimate disagrees with the real active slice
        // length (the two can diverge across restore/clamp/compaction paths,
        // and trusting a mismatched cache is exactly what corrupts token
        // accounting).
        if self.active_chars.is_dirty()
            || self.active_messages_count() != self.active_messages(all_messages).len()
        {
            self.active_messages(all_messages)
                .iter()
                .map(message_char_count)
                .sum()
        } else {
            self.active_chars.value()
        }
    }

    /// Get current token estimate using the caller's message list
    pub fn token_estimate_with(&self, all_messages: &[Message]) -> usize {
        estimate_compaction_tokens(
            self.active_summary.as_ref(),
            self.active_message_chars_with(all_messages),
            self.token_budget,
        )
    }

    /// Get current token estimate (backward compat — uses 0 messages, only summary + observed)
    pub fn token_estimate(&self) -> usize {
        estimate_compaction_tokens(self.active_summary.as_ref(), 0, self.token_budget)
    }

    /// Store provider-reported input token usage for compaction decisions.
    pub fn update_observed_input_tokens(&mut self, tokens: u64) {
        self.observed_input_tokens = Some(tokens);
    }

    /// Best-effort current token count using the caller's messages.
    pub fn effective_token_count_with(&self, all_messages: &[Message]) -> usize {
        let estimate = self.token_estimate_with(all_messages);
        let observed = self
            .observed_input_tokens
            .map_or(0, |tokens| usize::try_from(tokens).unwrap_or(0));
        estimate.max(observed)
    }

    /// Best-effort token count without message data (uses only observed tokens)
    pub fn effective_token_count(&self) -> usize {
        let estimate = self.token_estimate();
        let observed = self
            .observed_input_tokens
            .map_or(0, |tokens| usize::try_from(tokens).unwrap_or(0));
        estimate.max(observed)
    }

    /// Get current context usage as percentage (using caller's messages)
    pub fn context_usage_with(&self, all_messages: &[Message]) -> f32 {
        self.effective_token_count_with(all_messages) as f32 / self.token_budget as f32
    }

    /// Get current context usage (without messages, uses observed tokens only)
    pub fn context_usage(&self) -> f32 {
        self.effective_token_count() as f32 / self.token_budget as f32
    }

    /// Reactive trigger level from `[compaction] reactive_threshold`, clamped
    /// so a bad value can neither compact every turn nor never compact.
    pub fn reactive_threshold(&self) -> f32 {
        let configured = self.compaction_config.reactive_threshold;
        if configured.is_finite() {
            configured.clamp(MANUAL_COMPACT_MIN_THRESHOLD, COMPACTION_THRESHOLD)
        } else {
            COMPACTION_THRESHOLD
        }
    }

    /// Config-driven anti-thrash gate (cooldown + minimum reclaim). An invalid
    /// policy fails closed: auto-compaction stays blocked and the error is logged.
    pub(super) fn thrash_gate_blocks_with(&self, all_messages: &[Message]) -> bool {
        let (cooldown_turns, min_reclaim_tokens) = match self.compaction_config.thrash_policy() {
            Ok(Some(policy)) => policy,
            Ok(None) => return false,
            Err(err) => {
                crate::logging::error(&err);
                return true;
            }
        };
        let last = self.last_compaction.as_ref().and_then(|event| {
            Some(jcode_compaction_core::LastCompaction {
                turns_since: self.turns_since_last_compact,
                pre_tokens: event.pre_tokens?,
                post_tokens: event.post_tokens?,
            })
        });
        jcode_compaction_core::thrash_gate_blocks(
            jcode_compaction_core::ThrashPolicy {
                cooldown_turns,
                min_reclaim_tokens,
            },
            last,
            self.effective_token_count_with(all_messages) as u64,
        )
    }

    /// Apply `[compaction] max_summary_ratio`: keep the head in memory and
    /// offload the overflow to a checkpoint file under the jcode data dir.
    pub(super) fn cap_summary_text(&self, text: String) -> String {
        let ratio = match self.compaction_config.summary_ratio() {
            Ok(Some(ratio)) => ratio,
            Ok(None) => return text,
            Err(err) => {
                crate::logging::error(&err);
                return text;
            }
        };
        let ceiling = jcode_compaction_core::summary_char_ceiling(ratio, self.token_budget);
        let (head, Some(overflow)) =
            jcode_compaction_core::split_summary_at_ceiling(&text, ceiling)
        else {
            return text;
        };
        let path = jcode_storage::jcode_dir().map(|dir| {
            dir.join("compaction-overflow").join(format!(
                "{}-{}.md",
                std::process::id(),
                chrono::Utc::now().format("%Y%m%dT%H%M%S%.3f")
            ))
        });
        match path.and_then(|path| {
            std::fs::create_dir_all(path.parent().unwrap_or(&path))?;
            std::fs::write(&path, overflow)?;
            Ok(path)
        }) {
            Ok(path) => format!("{head}\n\n[Summary detail offloaded to {}]", path.display()),
            // Keep the full text rather than lose detail when the offload fails.
            Err(err) => {
                crate::logging::error(&format!("[compaction] summary offload failed: {err}"));
                text
            }
        }
    }
}
