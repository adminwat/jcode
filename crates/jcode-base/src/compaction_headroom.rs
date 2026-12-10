//! Policy-driven prefix-relative headroom for [`CompactionManager`]: the working trigger per
//! transport class, the low-yield reclaim floor and the thrash breaker. Thresholds come only from
//! `routing-policy.json` `invariants.compaction`; a missing or invalid block fails closed to the
//! legacy ratio trigger and writes one `policy_unavailable` row per manager.

use super::*;
use crate::routing_policy::{CompactionPolicy, telemetry};
use jcode_compaction_core::headroom::{self as core, HeadroomDecision, HeadroomInputs};
use serde_json::json;

pub(super) const HOOK: &str = "compaction";

#[derive(Debug, Default)]
pub(super) struct HeadroomState {
    /// Static system/skill/tool prefix, measured per request by the agent.
    static_prefix_tokens: usize,
    /// `persistent` or `stateless`; None until the agent reports the transport.
    transport_class: Option<&'static str>,
    /// Tool rounds observed (one per provider round trip).
    round: usize,
    /// Round index of each applied compaction, newest last, trimmed to the window.
    applied_rounds: VecDeque<usize>,
    /// The breaker row is written once per trip, not every round it stays open.
    breaker_reported: bool,
}

/// `persistent` for websocket and auto transports, `stateless` otherwise.
pub fn transport_class(transport: Option<&str>) -> &'static str {
    match transport.map(str::to_ascii_lowercase).as_deref() {
        Some(t) if t.contains("websocket") || t == "auto" => "persistent",
        _ => "stateless",
    }
}

impl CompactionManager {
    /// Static prompt prefix (system prompt + tool schemas) in tokens, refreshed per request.
    pub fn set_static_prefix_tokens(&mut self, tokens: usize) {
        self.headroom.static_prefix_tokens = tokens;
    }

    /// Active transport, used to pick the working trigger.
    pub fn set_transport(&mut self, transport: Option<&str>) {
        self.headroom.transport_class = Some(transport_class(transport));
    }

    /// One provider round trip elapsed; the unit the thrash window is measured in.
    pub fn note_round(&mut self) {
        self.headroom.round += 1;
    }

    /// Tokens the next compaction would summarize: the active slice before the recent tail.
    fn reclaimable_tokens(&self, all_messages: &[Message]) -> usize {
        let active = self.active_messages(all_messages);
        let cutoff = active.len().saturating_sub(RECENT_TURNS_TO_KEEP);
        active[..cutoff]
            .iter()
            .map(message_char_count)
            .sum::<usize>()
            / jcode_compaction_core::CHARS_PER_TOKEN
    }

    /// `Some(fire)` when the policy decides; `None` (legacy trigger) when it is unavailable.
    pub(super) fn headroom_decides(&self, all_messages: &[Message]) -> Option<bool> {
        let decision = self.headroom_decision(all_messages)?;
        Some(matches!(
            decision,
            HeadroomDecision::Working | HeadroomDecision::Safety
        ))
    }

    /// The policy's decision for the current context, or None when the policy is unavailable or
    /// the agent has not wired this manager (no transport reported), which keeps the legacy
    /// trigger for managers outside the agent loop.
    pub fn headroom_decision(&self, all_messages: &[Message]) -> Option<HeadroomDecision> {
        let class = self.headroom.transport_class?;
        let policy = match CompactionPolicy::load() {
            Ok(policy) => policy,
            Err(reason) => {
                self.report_policy_unavailable(&reason);
                return None;
            }
        };
        // Provider-observed input already includes the static prefix. The char estimate carries
        // a fixed SYSTEM_OVERHEAD_TOKENS guess for that prefix; swap it for the measured one.
        let observed = self.observed_input_tokens.map_or(0, |t| t as usize);
        let estimate = jcode_compaction_core::estimate_compaction_tokens(
            self.active_summary.as_ref(),
            self.active_message_chars_with(all_messages),
            0,
        );
        let tokens = observed.max(estimate + self.headroom.static_prefix_tokens);
        let reclaimable = self.reclaimable_tokens(all_messages);
        let decision = core::decide(HeadroomInputs {
            active_tokens: tokens,
            static_prefix_tokens: self.headroom.static_prefix_tokens,
            budget: self.token_budget,
            reclaimable_tokens: reclaimable,
            working_trigger: policy.working_trigger(class)?,
            working_token_ceiling: policy.working_token_ceiling,
            safety_ceiling: policy.safety_ceiling_ratio,
            min_reclaim_tokens: policy.min_reclaim_tokens,
            thrash_open: self.thrash_open(&policy),
        });
        if decision != HeadroomDecision::Hold {
            crate::logging::info(&format!(
                "[compaction/headroom] decision={decision:?} transport={class} tokens={tokens} static_prefix={} budget={} reclaimable={reclaimable} min_reclaim={}",
                self.headroom.static_prefix_tokens, self.token_budget, policy.min_reclaim_tokens,
            ));
        }
        Some(decision)
    }

    fn thrash_open(&self, policy: &CompactionPolicy) -> bool {
        let history: Vec<usize> = self.headroom.applied_rounds.iter().copied().collect();
        core::thrash_open(
            &history,
            self.headroom.round,
            policy.thrash_window_rounds,
            policy.max_compactions_per_window,
        )
    }

    /// Book-keeping after an applied compaction: its round enters the thrash window, and the
    /// first time the window trips a `thrash_breaker` row is written.
    pub(super) fn record_headroom_compaction(&mut self) {
        let round = self.headroom.round;
        self.headroom.applied_rounds.push_back(round);
        let Ok(policy) = CompactionPolicy::load() else {
            return;
        };
        while self
            .headroom
            .applied_rounds
            .front()
            .is_some_and(|r| round.saturating_sub(*r) >= policy.thrash_window_rounds)
        {
            self.headroom.applied_rounds.pop_front();
        }
        if !self.thrash_open(&policy) {
            self.headroom.breaker_reported = false;
        } else if !self.headroom.breaker_reported {
            self.headroom.breaker_reported = true;
            telemetry(
                HOOK,
                json!({"event": "thrash_breaker", "compactions_in_window": self.headroom.applied_rounds.len(),
                       "window_rounds": policy.thrash_window_rounds, "round": round,
                       "expanded_trigger": policy.safety_ceiling_ratio}),
            );
            crate::logging::warn(&format!(
                "[compaction] thrash_breaker open: {} compactions in {} rounds; trigger raised to safety ceiling {}",
                self.headroom.applied_rounds.len(),
                policy.thrash_window_rounds,
                policy.safety_ceiling_ratio
            ));
        }
    }

    fn report_policy_unavailable(&self, reason: &str) {
        // `&self` decision path: report through a process-wide once-per-reason latch so a missing
        // policy does not flood the ledger on every round.
        static REPORTED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
        let mut last = REPORTED.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_deref() == Some(reason) {
            return;
        }
        *last = Some(reason.to_string());
        crate::logging::warn(&format!(
            "[compaction] invariants.compaction unavailable, legacy trigger in force: {reason}"
        ));
        telemetry(
            HOOK,
            json!({"event": "policy_unavailable", "reason": reason}),
        );
    }
}

#[cfg(test)]
#[path = "compaction_headroom_tests.rs"]
mod tests;
