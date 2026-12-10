//! Prefix-relative working headroom, the low-yield floor and the thrash window.
//!
//! Pure functions so every guard is unit-testable without a manager or provider. Thresholds come
//! from `routing-policy.json` `invariants.compaction`, never from constants here.

/// Share of the WORKING room in use: conversation tokens over the room left once the static
/// prefix (system prompt, skills, tool schemas) is subtracted from the budget. A large static
/// prefix therefore never collapses the room the trigger measures. `None` when the prefix fills
/// the whole budget, so callers fall back to the total-usage safety ceiling.
pub fn working_usage(
    active_tokens: usize,
    static_prefix_tokens: usize,
    budget: usize,
) -> Option<f32> {
    let room = budget
        .checked_sub(static_prefix_tokens)
        .filter(|r| *r > 0)?;
    Some(active_tokens.saturating_sub(static_prefix_tokens) as f32 / room as f32)
}

/// Decision for an automatic compaction under the policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadroomDecision {
    /// Below every trigger.
    Hold,
    /// Working headroom crossed its transport's trigger.
    Working,
    /// Total usage crossed the safety ceiling; fires even while the thrash breaker is open.
    Safety,
    /// A trigger fired but the slice to summarize is below the reclaim floor.
    LowYield,
    /// Working trigger fired while the thrash breaker is open; deferred to the safety ceiling.
    Thrashing,
}

/// Inputs for [`decide`], all in tokens except the ratios.
#[derive(Debug, Clone, Copy)]
pub struct HeadroomInputs {
    pub active_tokens: usize,
    pub static_prefix_tokens: usize,
    pub budget: usize,
    /// Tokens the next compaction would summarize away.
    pub reclaimable_tokens: usize,
    pub working_trigger: f32,
    pub working_token_ceiling: usize,
    pub safety_ceiling: f32,
    pub min_reclaim_tokens: usize,
    pub thrash_open: bool,
}

pub fn decide(i: HeadroomInputs) -> HeadroomDecision {
    let total = i.active_tokens as f32 / i.budget.max(1) as f32;
    let safety = total >= i.safety_ceiling;
    let working = i.active_tokens.saturating_sub(i.static_prefix_tokens) >= i.working_token_ceiling;
    if !safety && !working {
        return HeadroomDecision::Hold;
    }
    if i.reclaimable_tokens < i.min_reclaim_tokens {
        return HeadroomDecision::LowYield;
    }
    if safety {
        HeadroomDecision::Safety
    } else if i.thrash_open {
        HeadroomDecision::Thrashing
    } else {
        HeadroomDecision::Working
    }
}

/// Thrash breaker: `max` or more applied compactions whose round falls inside the last `window`
/// rounds. `history` holds the round index of each applied compaction.
pub fn thrash_open(history: &[usize], current_round: usize, window: usize, max: usize) -> bool {
    max > 0
        && history
            .iter()
            .filter(|r| current_round.saturating_sub(**r) < window)
            .count()
            >= max
}

#[cfg(test)]
#[path = "headroom_tests.rs"]
mod tests;
