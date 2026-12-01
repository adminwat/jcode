//! Phase-aware effort and hierarchical step budgets: the two decisions the router makes about
//! HOW MUCH, as opposed to WHICH MODEL (tiers, breakers and catalog stay in the parent module).
//!
//! Separate file because both answers read the same `phases` and `invariants.budget.steps`
//! policy blocks and nothing else, and the router module is already at its size budget.

use super::{Policy, has_word, strs};
use serde_json::Value;
use std::collections::HashMap;

/// Verdict of the step budget for one session tree.
///
/// `winding_down` is the soft ceiling: new breadth (`refuse`) is declined while the reserve keeps
/// verification and ship spendable. `exhausted` means even the reserved phases are out. The two are
/// separate because a hard stop at the ceiling is exactly what strands uncommitted work.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct WindDown {
    pub winding_down: bool,
    pub exhausted: bool,
    pub refuse: Vec<String>,
}

impl WindDown {
    /// Does the soft ceiling refuse `capability`?
    ///
    /// The policy names CAPABILITY CLASSES, not tool names, and every comparison against that
    /// vocabulary goes through here: a brake that spelled the token inline read as a bound while
    /// testing a string the policy never emits, so fan-out stayed uncapped with every suite green.
    pub(crate) fn refuses(&self, capability: &str) -> bool {
        self.refuse.iter().any(|r| r == capability)
    }
}

/// The policy's capability class for opening another worker, and the step unit a spawn charges.
///
/// Both are the policy's own spelling (`invariants.budget.steps.on_soft_ceiling.refuse` and the
/// metered `max_*` leaves), named here once so a caller cannot invent a synonym that silently
/// matches nothing.
pub(crate) const SPAWN_CAPABILITY: &str = "subagent_spawn";
pub(crate) const SPAWN_STEP_UNIT: &str = "max_steps";

impl Policy {
    // ---- phase-aware effort -------------------------------------------------------------------
    // Tiers pick a MODEL; nothing picked an EFFORT, so effort came from one global config pin
    // (`agents.swarm_effort`) applied to every worker regardless of what the worker was doing,
    // with the coordinator's own pin left unset and silently defaulting. These read the policy's
    // `phases` block so the lifecycle phase decides depth and a low rolling quota lowers it.

    fn effort_ladder(&self) -> Vec<String> {
        strs(&self.raw, "/phases/effort_order")
    }

    /// Prompt -> lifecycle phase, by the policy's own marker lists in `phases.order` order.
    pub(crate) fn classify_phase(&self, prompt: &str) -> String {
        let p = prompt.to_lowercase();
        let order = strs(&self.raw, "/phases/order");
        for phase in &order {
            for marker in strs(&self.raw, &format!("/phases/classify/{phase}/markers")) {
                if has_word(&p, &marker) {
                    return phase.clone();
                }
            }
        }
        self.raw
            .pointer("/phases/default_phase")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| order.first().cloned())
            .unwrap_or_default()
    }

    /// Reasoning effort for one phase, bounded by `phases.max_effort`.
    pub(crate) fn phase_effort(&self, phase: &str) -> Option<String> {
        let ladder = self.effort_ladder();
        let want = self
            .raw
            .pointer(&format!("/phases/classify/{phase}/effort"))
            .and_then(Value::as_str)?;
        let idx = ladder.iter().position(|e| e == want)?;
        let ceiling = self
            .raw
            .pointer("/phases/max_effort")
            .and_then(Value::as_str)
            .and_then(|c| ladder.iter().position(|e| e == c))
            .unwrap_or(ladder.len().saturating_sub(1));
        ladder.get(idx.min(ceiling)).cloned()
    }

    /// Effort after the rolling-quota low-watermarks are applied.
    ///
    /// `remaining` maps a policy window (`window_s`) to the share of that window still available,
    /// as the live route usage reports it. A window absent from the map is NOT assumed spent: a
    /// provider that does not report usage must not silently downgrade every session. Each crossed
    /// watermark steps one level down the ladder, floored at `min_effort`, and a phase listed in
    /// `never_below_for_phases` never drops below that floor -- the wind-down allowance is useless
    /// if the step-down breaks the step that proves the work.
    pub(crate) fn effort_for(&self, phase: &str, remaining: &HashMap<u64, f64>) -> Option<String> {
        let ladder = self.effort_ladder();
        let base = self.phase_effort(phase)?;
        let mut idx = ladder.iter().position(|e| e == &base)?;
        let windows = self
            .raw
            .pointer("/phases/quota_step_down/windows")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let mut crossed = 0usize;
        for w in windows {
            let Some(window_s) = w.get("window_s").and_then(Value::as_u64) else {
                continue;
            };
            let Some(watermark) = w.get("remaining_fraction").and_then(Value::as_f64) else {
                continue;
            };
            if remaining
                .get(&window_s)
                .is_some_and(|have| *have < watermark)
            {
                crossed += 1;
            }
        }
        idx = idx.saturating_sub(crossed);
        let floor = self
            .raw
            .pointer("/phases/quota_step_down/min_effort")
            .and_then(Value::as_str)
            .and_then(|m| ladder.iter().position(|e| e == m));
        if let Some(floor) = floor {
            let protected = strs(&self.raw, "/phases/quota_step_down/never_below_for_phases")
                .iter()
                .any(|p| p == phase);
            if protected || crossed > 0 {
                idx = idx.max(floor);
            }
        }
        ladder.get(idx).cloned()
    }

    // ---- hierarchical step budget + wind-down -------------------------------------------------

    /// Step limits from the policy, as (pointer leaf, limit) pairs. Empty when unconfigured, so a
    /// policy without the block behaves exactly as before rather than inventing a cap.
    pub(crate) fn step_limits(&self) -> Vec<(&'static str, u64)> {
        ["max_steps", "max_turns", "max_iterations", "max_tool_calls"]
            .into_iter()
            .filter_map(|k| {
                self.num(&format!("/invariants/budget/steps/{k}"))
                    .map(|v| (k, v))
            })
            .collect()
    }

    fn soft_fraction(&self) -> f64 {
        self.raw
            .pointer("/invariants/budget/steps/soft_fraction")
            .and_then(Value::as_f64)
            .filter(|f| *f > 0.0 && *f < 1.0)
            .unwrap_or(1.0)
    }

    pub(crate) fn step_reserve(&self) -> u64 {
        self.num("/invariants/budget/steps/reserve/steps")
            .unwrap_or(0)
    }

    pub(crate) fn reserve_phases(&self) -> Vec<String> {
        strs(&self.raw, "/invariants/budget/steps/reserve/for_phases")
    }

    pub(crate) fn soft_ceiling_refusals(&self) -> Vec<String> {
        strs(&self.raw, "/invariants/budget/steps/on_soft_ceiling/refuse")
    }

    /// Wind-down verdict for a session that has spent `used` of each metered step unit.
    ///
    /// `used` is keyed by the same leaf names `step_limits` returns, and is charged at the ROOT
    /// session (`shared_state.step_pool_scope`), so a parallel worker spends from the same pool as
    /// its coordinator -- without that, N workers multiply the burn by N and a per-agent cap reads
    /// as a bound while bounding nothing.
    pub(crate) fn wind_down(&self, used: &HashMap<String, u64>, phase: &str) -> WindDown {
        let limits = self.step_limits();
        if limits.is_empty() {
            return WindDown::default();
        }
        let soft = self.soft_fraction();
        let reserve = self.step_reserve();
        let reserved_phase = self.reserve_phases().iter().any(|p| p == phase);
        let mut verdict = WindDown::default();
        for (key, limit) in limits {
            let spent = used.get(key).copied().unwrap_or(0);
            // The reserve is withheld from the general pool: non-reserved phases hit the ceiling
            // `reserve` steps early, which is what leaves budget for proving and shipping.
            let usable = if reserved_phase {
                limit
            } else {
                limit.saturating_sub(reserve)
            };
            if spent >= usable {
                verdict.exhausted = true;
            }
            if (spent as f64) >= (usable as f64) * soft {
                verdict.winding_down = true;
            }
        }
        if verdict.winding_down {
            verdict.refuse = self.soft_ceiling_refusals();
        }
        verdict
    }
}

/// Charge one `unit` to `root_session`'s pool and report what that tree may still do.
///
/// This is the LIVE reader of the step budget: everything above computes from a policy and a count,
/// and without a caller the whole block would be dead code that merely reads as a bound. `phase`
/// comes from [`Policy::classify_phase`], so verification and ship keep spending the reserve. No
/// policy, or unreadable shared state, means no bound rather than one nobody can account for.
fn charge_step(policy: &Policy, root_session: &str, unit: &str, phase: &str) -> WindDown {
    match super::with_state(|st| {
        let pool = st.steps.entry(root_session.to_string()).or_default();
        *pool.entry(unit.to_string()).or_insert(0) += 1;
        pool.clone()
    }) {
        Some(used) => policy.wind_down(&used, phase),
        None => WindDown::default(),
    }
}

/// Charge one spawn to `root_session`'s pool and refuse it when the tree is winding down.
///
/// Refuses only what the policy names as new breadth: the reserve stays spendable, so a session at
/// its soft ceiling can still finish, verify and ship the work it already started. `task` is the
/// worker's own prompt, which is what decides the phase. An absent policy charges nothing and
/// refuses nothing. Lives here, with [`SPAWN_CAPABILITY`] and [`SPAWN_STEP_UNIT`], so the spawn
/// path cannot spell either token itself -- the defect this replaces was exactly that.
pub(crate) fn gate_spawn(root_session: &str, task: &str) -> anyhow::Result<()> {
    // One load for both the phase and the charge: two would let the policy change between them.
    let Some(policy) = Policy::load() else {
        return Ok(());
    };
    let phase = policy.classify_phase(task);
    if charge_step(&policy, root_session, SPAWN_STEP_UNIT, &phase).refuses(SPAWN_CAPABILITY) {
        anyhow::bail!(
            "step budget: this session tree is winding down, so no new workers are spawned. \
             Its reserve is held for verifying and shipping the work already in flight."
        );
    }
    Ok(())
}
