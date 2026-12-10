//! Phase-aware effort and hierarchical step budgets: the two decisions the router makes about
//! HOW MUCH, as opposed to WHICH MODEL (tiers, breakers and catalog stay in the parent module).
//!
//! Separate file because both answers read the same `phases` and `invariants.budget.steps`
//! policy blocks and nothing else, and the router module is already at its size budget.

use super::{Policy, has_word, strs};
use serde_json::Value;
use std::collections::HashMap;

/// Only explicitly named rolling durations can match policy windows. An unknown label (including
/// a calendar month) or invalid utilization remains unknown rather than becoming spent quota.
fn quota_window_seconds(label: &str) -> Option<u64> {
    let label = label.trim();
    let (count, unit) = label
        .strip_suffix("-hour window")
        .map(|n| (n, 3600))
        .or_else(|| label.strip_suffix("-day window").map(|n| (n, 86400)))
        .or_else(|| label.strip_suffix("-second window").map(|n| (n, 1)))
        .or_else(|| label.strip_suffix('h').map(|n| (n, 3600)))
        .or_else(|| label.strip_suffix('d').map(|n| (n, 86400)))?;
    count
        .parse::<u64>()
        .ok()?
        .checked_mul(unit)
        .filter(|n| *n > 0)
}

pub(crate) fn account_remaining_quota(provider: &str, label: Option<&str>) -> HashMap<u64, f64> {
    use crate::usage::{MultiAccountProviderKind, cached_account_usage_snapshot};
    let kind = match provider.split('@').next().unwrap_or(provider) {
        "claude" | "anthropic" | "claude-oauth" => MultiAccountProviderKind::Anthropic,
        "openai" | "openai-oauth" => MultiAccountProviderKind::OpenAI,
        _ => return HashMap::new(),
    };
    let Some(snapshot) = label.and_then(|label| cached_account_usage_snapshot(kind, label)) else {
        return HashMap::new();
    };
    let mut remaining = HashMap::<u64, f64>::new();
    for (label, ratio) in [
        (snapshot.primary_label.as_deref(), snapshot.five_hour_ratio),
        (
            snapshot.secondary_label.as_deref(),
            snapshot.seven_day_ratio,
        ),
    ] {
        if let (Some(seconds), Some(ratio)) = (label.and_then(quota_window_seconds), ratio)
            && ratio.is_finite()
            && (0.0..=1.0).contains(&ratio)
        {
            remaining.insert(seconds, 1.0 - f64::from(ratio));
        }
    }
    remaining
}

#[cfg(test)]
pub(crate) struct QuotaFixture {
    _home: crate::auth::test_sandbox::AuthTestSandbox,
    previous: Option<std::ffi::OsString>,
}

#[cfg(test)]
impl QuotaFixture {
    pub(crate) fn new() -> Self {
        let home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let path = home.root().join("routing-policy.json");
        let mut policy: Value =
            serde_json::from_str(include_str!("best_fit_router_fixture.json")).unwrap();
        policy["phases"]["startup_effort_normalization"] =
            serde_json::json!({"require_registry_approved": true});
        policy["phases"]["startup_phase"] = serde_json::json!("planning");
        policy["phases"]["local_preferences"] = serde_json::json!({
            "unapproved_primary": "registry_primary", "unapproved_background": "clear",
            "telemetry_event": "model_preferences_reconciled"
        });
        std::fs::write(&path, policy.to_string()).unwrap();
        let previous = std::env::var_os("JCODE_ROUTING_POLICY");
        crate::env::set_var("JCODE_ROUTING_POLICY", path);
        assert!(
            Policy::load().is_some(),
            "quota fixture policy must be admitted"
        );
        Self {
            _home: home,
            previous,
        }
    }

    pub(crate) fn report(&self, label: &str, five: &str, seven: &str) {
        let mut headers = reqwest::header::HeaderMap::new();
        let reset = (chrono::Utc::now() + chrono::Duration::days(2))
            .timestamp()
            .to_string();
        for (window, ratio) in [("5h", five), ("7d", seven)] {
            headers.insert(
                reqwest::header::HeaderName::from_bytes(
                    format!("anthropic-ratelimit-unified-{window}-utilization").as_bytes(),
                )
                .unwrap(),
                ratio.parse().unwrap(),
            );
            headers.insert(
                reqwest::header::HeaderName::from_bytes(
                    format!("anthropic-ratelimit-unified-{window}-reset").as_bytes(),
                )
                .unwrap(),
                reset.parse().unwrap(),
            );
        }
        crate::usage::record_anthropic_response_limits("quota-fixture", Some(label), &headers);
    }
}

#[cfg(test)]
impl Drop for QuotaFixture {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => crate::env::set_var("JCODE_ROUTING_POLICY", value),
            None => crate::env::remove_var("JCODE_ROUTING_POLICY"),
        }
    }
}

#[cfg(test)]
#[test]
fn quota_window_duration_requires_explicit_reported_duration() {
    for (label, expected) in [
        ("5h", 18000),
        ("7d", 604800),
        ("5-hour window", 18000),
        ("7-day window", 604800),
        ("90-second window", 90),
    ] {
        assert_eq!(quota_window_seconds(label), Some(expected));
    }
    for label in [
        "Monthly window",
        "primary",
        "5h model-specific",
        "0h",
        "18446744073709551615d",
    ] {
        assert_eq!(quota_window_seconds(label), None);
    }
}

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

/// The step units a turn and a tool call charge, in the policy's own spelling.
///
/// `step_limits` meters four leaves; before these, only `max_steps` was ever charged, so
/// `max_turns` and `max_tool_calls` were declared bounds that counted nothing. A unit no caller
/// charges is indistinguishable from a unit with no limit.
pub(crate) const TURN_STEP_UNIT: &str = "max_turns";
pub(crate) const TOOL_CALL_STEP_UNIT: &str = "max_tool_calls";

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
            .and_then(|c| ladder.iter().position(|e| e == c))?;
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

    /// Effort a live turn should use, or `None` to leave the current level alone.
    ///
    /// Returns the phase effort for `task` when it sits strictly above `current` on the
    /// ladder: a planning or implementation prompt landing on a session pinned at `low` is raised,
    /// while an operator who chose a higher level than the policy would is never stepped down
    /// mid-session (the quota step-down is the one sanctioned way down). `current` unknown or off
    /// the ladder means the provider has no effort to set, so nothing is returned.
    pub(crate) fn escalated_effort(
        &self,
        task: &str,
        current: Option<&str>,
        remaining: &HashMap<u64, f64>,
    ) -> Option<String> {
        let phase = self.classify_phase(task);
        let want = self.effort_for(&phase, remaining)?;
        let ladder = self.effort_ladder();
        let rank = |e: &str| ladder.iter().position(|x| x == e);
        let (cur, want_rank) = (rank(current?)?, rank(&want)?);
        let quota_lowered = want_rank < rank(&self.phase_effort(&phase)?)?;
        (want_rank > cur || (quota_lowered && want_rank < cur)).then_some(want)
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
    charge_units(policy, root_session, unit, 1, phase)
}

/// Charge `n` of `unit` in ONE state write, and report the resulting verdict.
///
/// A round of tool calls charges its whole width at once: looping `charge_step` would take the
/// shared-state lock per call and let a concurrent worker interleave, so a 6-tool batch could be
/// metered against six different pool snapshots. `n == 0` still reads the pool, because a verdict
/// is wanted even on a round that charged nothing.
fn charge_units(policy: &Policy, root_session: &str, unit: &str, n: u64, phase: &str) -> WindDown {
    match super::with_state(|st| {
        let pool = st.steps.entry(root_session.to_string()).or_default();
        *pool.entry(unit.to_string()).or_insert(0) += n;
        pool.clone()
    }) {
        Some(used) => policy.wind_down(&used, phase),
        None => WindDown::default(),
    }
}

/// The pool key for a session: its coordinator when it has one, else itself.
///
/// `shared_state.step_pool_scope` is `root_session`, so a worker must spend from the pool its
/// coordinator spends from -- charging each worker its own pool would let N workers multiply the
/// budget by N, which is the defect a per-agent cap leaves open.
///
/// shortcut: resolves ONE level, from the session's own `parent_id`, which is exactly the
/// coordinator for a swarm worker. A grandchild charges its parent rather than the true root, so a
/// three-deep tree can hold two pools; upgrade to a walk of the parent chain if nested swarms
/// (a worker that itself coordinates) become real.
pub(crate) fn pool_key<'a>(session_id: &'a str, parent_id: Option<&'a str>) -> &'a str {
    parent_id
        .filter(|p| !p.trim().is_empty())
        .unwrap_or(session_id)
}

/// Charge one turn of `root_session`'s tree and report whether it is winding down.
///
/// Metering a turn NEVER refuses it: the turn is how in-flight work gets finished, verified and
/// shipped, and the policy's ceiling is a narrowing rather than a kill (`_soft_doc`). The verdict
/// is returned so the caller can surface the wind-down, and the charge is what later makes
/// [`gate_spawn`] refuse new breadth. `prompt` decides the phase, so a verification or ship turn
/// spends the reserve.
fn charge_turn(root_session: &str, prompt: &str) -> WindDown {
    let Some(policy) = Policy::load() else {
        return WindDown::default();
    };
    let phase = policy.classify_phase(prompt);
    charge_step(&policy, root_session, TURN_STEP_UNIT, &phase)
}

/// Charge `calls` tool calls of `root_session`'s tree and report whether it is winding down.
///
/// Like [`charge_turn`] this records rather than refuses: cutting a tool call off mid-turn is what
/// strands uncommitted edits. Charging the real width (not one per round) is the point -- a
/// parallel batch is exactly the shape that burns a tool-call budget fastest.
fn charge_tool_calls(root_session: &str, prompt: &str, calls: u64) -> WindDown {
    let Some(policy) = Policy::load() else {
        return WindDown::default();
    };
    let phase = policy.classify_phase(prompt);
    charge_units(&policy, root_session, TOOL_CALL_STEP_UNIT, calls, &phase)
}

/// Meter one session's turn and tool-call spend against its tree's pool.
///
/// The one entry point the agent loop calls, so a call site never resolves the pool key, names a
/// step unit, or digs the prompt out itself: all three are this module's vocabulary, and the spawn
/// brake's original defect was a caller spelling a policy token that the policy never emits.
///
/// Metering NEVER refuses the turn -- the turn is how in-flight work gets finished, verified and
/// shipped, and the policy's ceiling is a narrowing rather than a kill (`_soft_doc`). The charge is
/// what later makes [`gate_spawn`] refuse new breadth. The latest user message decides the phase,
/// so a verification or ship turn spends the reserve.
pub(crate) fn meter_turn(session: &jcode_base::session::Session, tool_calls: usize) {
    // No user message yet means no markers to classify, so the policy's own `default_phase`
    // decides. An empty prompt is the honest input here, not a swallowed failure.
    let prompt = session
        .messages
        .iter()
        .rev()
        .find(|m| m.role == jcode_message_types::Role::User)
        .map_or(String::new(), |m| {
            m.content
                .iter()
                .filter_map(|b| match b {
                    jcode_message_types::ContentBlock::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(" ")
        });
    let root = pool_key(&session.id, session.parent_id.as_deref());
    let verdict = charge_turn(root, &prompt);
    let verdict = if tool_calls == 0 {
        verdict
    } else {
        charge_tool_calls(root, &prompt, tool_calls as u64)
    };
    if verdict.winding_down {
        crate::logging::info(&format!(
            "step budget: session tree {root} is winding down (refusing {}); \
             the reserve stays spendable for verification and ship",
            verdict.refuse.join(", ")
        ));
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
