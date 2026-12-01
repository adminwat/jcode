//! On-cap work budget for a session tree. Lives in its own file because the type, its defaults
//! and its three accessors are self-contained, and `lib.rs` is at its size budget.

use serde::{Deserialize, Serialize};

/// On-cap work budget for a session tree, in the units a loop actually burns.
///
/// Before this existed, the only bound anywhere in the runtime was a METERED TOKEN cap whose
/// over-budget spill target was the on-cap subscription seat, so a sustained high-effort loop had
/// no limit at all: no step, turn, iteration or tool-call key existed in this crate, in the default
/// config template, or in any live config. Three properties make this a bound rather than a number:
///
///  * **Hierarchical.** A spawned worker charges the ROOT session's pool, so N parallel workers
///    cannot multiply the burn by N. A per-agent cap would read as a bound while bounding nothing.
///  * **Soft before hard.** At `soft_fraction` of any limit the session WINDS DOWN (no new broad
///    discovery, no new spawns, no new fan-out) instead of stopping. A hard stop at the ceiling is
///    what strands uncommitted edits.
///  * **Reserved.** `reserve_steps` is withheld from the general pool and spendable only by the
///    verification and ship phases, so in-flight work always has budget left to be proven and
///    merged. The phases themselves are classified by the routing policy, not named here.
///
/// `0` on any limit disables that limit. The routing policy is the cross-runtime source of truth;
/// these keys are the per-runtime fallback in the documented precedence order.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StepBudgetConfig {
    /// Env override: `JCODE_STEP_BUDGET_MAX_STEPS`.
    #[serde(default)]
    pub max_steps: u64,
    /// Env override: `JCODE_STEP_BUDGET_MAX_TURNS`.
    #[serde(default)]
    pub max_turns: u64,
    /// Env override: `JCODE_STEP_BUDGET_MAX_ITERATIONS`.
    #[serde(default)]
    pub max_iterations: u64,
    /// Env override: `JCODE_STEP_BUDGET_MAX_TOOL_CALLS`.
    #[serde(default)]
    pub max_tool_calls: u64,
    /// Fraction of a limit at which wind-down starts. Outside `(0,1)` means "no soft ceiling".
    /// Env override: `JCODE_STEP_BUDGET_SOFT_FRACTION`.
    #[serde(default = "default_step_soft_fraction")]
    pub soft_fraction: f64,
    /// Steps withheld for verification and ship.
    /// Env override: `JCODE_STEP_BUDGET_RESERVE_STEPS`.
    #[serde(default)]
    pub reserve_steps: u64,
    /// Charge a spawned worker's steps to the root session's pool. Defaults to true: the
    /// fan-out multiplication this prevents is the whole reason the pool is shared.
    /// Env override: `JCODE_STEP_BUDGET_SHARED_POOL`.
    #[serde(default = "default_step_shared_pool")]
    pub shared_pool: bool,
}

fn default_step_soft_fraction() -> f64 {
    0.8
}

fn default_step_shared_pool() -> bool {
    true
}

impl Default for StepBudgetConfig {
    fn default() -> Self {
        Self {
            max_steps: 0,
            max_turns: 0,
            max_iterations: 0,
            max_tool_calls: 0,
            soft_fraction: default_step_soft_fraction(),
            reserve_steps: 0,
            shared_pool: default_step_shared_pool(),
        }
    }
}

impl StepBudgetConfig {
    /// Configured limits as (unit, limit) pairs, skipping the disabled ones. The unit names match
    /// the routing policy's own leaf names, so one vocabulary spans the policy and the config.
    pub fn limits(&self) -> Vec<(&'static str, u64)> {
        [
            ("max_steps", self.max_steps),
            ("max_turns", self.max_turns),
            ("max_iterations", self.max_iterations),
            ("max_tool_calls", self.max_tool_calls),
        ]
        .into_iter()
        .filter(|(_, v)| *v > 0)
        .collect()
    }

    /// Steps a non-reserved phase may spend against `limit`: the reserve is withheld, so breadth
    /// stops before the pool is empty and the proving step still has room.
    pub fn usable(&self, limit: u64, reserved_phase: bool) -> u64 {
        if reserved_phase {
            limit
        } else {
            limit.saturating_sub(self.reserve_steps)
        }
    }

    /// True once `spent` has reached the soft ceiling of `limit` for this phase.
    pub fn winding_down(&self, limit: u64, spent: u64, reserved_phase: bool) -> bool {
        let usable = self.usable(limit, reserved_phase);
        if usable == 0 {
            return spent > 0;
        }
        let fraction = if self.soft_fraction > 0.0 && self.soft_fraction < 1.0 {
            self.soft_fraction
        } else {
            1.0
        };
        (spent as f64) >= (usable as f64) * fraction
    }
}
