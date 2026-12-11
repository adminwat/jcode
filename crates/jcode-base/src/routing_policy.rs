//! Discovery of the control-plane `routing-policy.json`, its telemetry ledger, and the
//! transport block that bounds persistent-socket recovery.
//!
//! One resolver serves every consumer (the best-fit router in jcode-app-core and the provider
//! transports), so a policy found by one is the policy found by all.
//!
//! Resolution order, first hit wins:
//!   1. `JCODE_ROUTING_POLICY` -- explicit path, or `off` to disable routing entirely.
//!   2. Configured global control-plane roots (`JCODE_CONTROL_PLANE_DIRS`, colon-separated).
//!   3. The machine-global policy projection, independent of session `JCODE_HOME`.
//!   4. Immediate children of the configured home workspace parents containing the file.
//!      No repository name appears here: the file's own presence identifies it.
//!
//! Until 2026-11-30 the router used one hardcoded `<home>/code/<repo>/...` path, so a
//! control-plane checkout anywhere else silently fell back to built-in defaults.

use serde_json::Value;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

fn policy_file_name() -> &'static str {
    "routing-policy.json"
}

fn first_existing(candidates: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    candidates.into_iter().find(|p| p.is_file())
}

fn policy_from_search_roots() -> Option<PathBuf> {
    let name = policy_file_name();
    if let Ok(dirs) = std::env::var("JCODE_CONTROL_PLANE_DIRS")
        && !dirs.trim().is_empty()
    {
        return first_existing(
            dirs.split(':')
                .filter(|d| !d.trim().is_empty())
                .filter_map(|d| dirs::home_dir().map(|home| home.join(d.trim()).join(name))),
        );
    }
    // No roots configured: scan the immediate children of the home workspace parents. The parents
    // themselves are read from the environment, so no directory name is compiled in.
    let home = dirs::home_dir()?;
    // Unset or blank means the home directory itself is the only workspace parent.
    let parents: Vec<PathBuf> = match std::env::var("JCODE_WORKSPACE_PARENTS") {
        Ok(p) if !p.trim().is_empty() => p
            .split(':')
            .filter(|d| !d.trim().is_empty())
            .map(|d| home.join(d))
            .collect(),
        _ => vec![home.clone()],
    };
    for parent in parents {
        let direct = parent.join(name);
        if direct.is_file() {
            return Some(direct);
        }
        let Ok(entries) = std::fs::read_dir(&parent) else {
            continue;
        };
        let mut hits: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path().join(name))
            .filter(|p| p.is_file())
            .collect();
        hits.sort(); // deterministic pick when a machine holds several checkouts
        if let Some(found) = hits.into_iter().next() {
            return Some(found);
        }
    }
    None
}

/// Path of the active routing policy, or `None` when routing is off or no policy exists.
pub fn policy_path() -> Option<PathBuf> {
    let canonical = resolve_policy_path();
    if let (Some(path), Ok(cwd)) = (&canonical, std::env::current_dir()) {
        let local = cwd.join(policy_file_name());
        if local.is_file() && local != *path {
            telemetry(
                "routing-policy",
                serde_json::json!({
                    "event": "canonical_precedence_resolved",
                    "action": "canonical_invariant_wins",
                    "canonical_policy": path,
                    "ignored_cwd_policy": local,
                }),
            );
        }
    }
    canonical
}

fn resolve_policy_path() -> Option<PathBuf> {
    match std::env::var("JCODE_ROUTING_POLICY") {
        Ok(p) if p == "off" => return None,
        Ok(p) if !p.trim().is_empty() => return dirs::home_dir().map(|home| home.join(p.trim())),
        _ => {}
    }
    if std::env::var("JCODE_CONTROL_PLANE_DIRS").is_ok_and(|roots| !roots.trim().is_empty()) {
        return policy_from_search_roots();
    }
    // Session storage overrides must never replace the machine's canonical policy projection.
    if let Some(found) = dirs::home_dir()
        .and_then(|home| first_existing([home.join(".jcode").join(policy_file_name())]))
    {
        return Some(found);
    }
    policy_from_search_roots()
}

/// Parsed policy document, re-read on each call: the file is small and edits must apply
/// without a restart.
pub fn load_raw() -> Option<Value> {
    let path = policy_path()?;
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => {
            crate::logging::warn(&format!(
                "routing-policy {} unreadable: {e}",
                path.display()
            ));
            return None;
        }
    };
    match serde_json::from_str(&text) {
        Ok(v) => Some(v),
        Err(e) => {
            crate::logging::warn(&format!("routing-policy.json invalid: {e}"));
            None
        }
    }
}

/// Append one row to the operator's hook-telemetry ledger. `hook` names the emitter.
/// Follows `JCODE_HOME`, so fixture sessions never write into the live ledger.
pub fn telemetry(hook: &str, event: Value) {
    let Ok(home) = crate::storage::jcode_dir() else {
        return;
    };
    let logs = home.join("logs");
    if let Err(e) = std::fs::create_dir_all(&logs) {
        crate::logging::warn(&format!("{hook} telemetry dir unavailable: {e}"));
        return;
    }
    let mut row = serde_json::json!({
        "ts": chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "hook": hook,
    });
    if let (Some(o), Value::Object(e)) = (row.as_object_mut(), event) {
        o.extend(e);
    }
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(logs.join("hook-telemetry.jsonl"))
        .and_then(|mut f| writeln!(f, "{row}"));
    if let Err(e) = written {
        crate::logging::warn(&format!("{hook} telemetry write failed: {e}"));
    }
}

/// `invariants.transport`: how a persistent transport degrades and recovers.
#[derive(Debug, Clone, PartialEq)]
pub struct TransportPolicy {
    /// First cooldown after a persistent-transport failure.
    pub cooldown_base: Duration,
    /// Cap on the doubling cooldown.
    pub cooldown_max: Duration,
    /// Share of each cooldown randomized away, so concurrent sessions that failed together do
    /// not all re-probe in the same instant (reconnect storm).
    pub jitter_fraction: f64,
    /// Server-side compaction threshold, in tokens, per transport. Keyed by transport name.
    pub context_ceiling_tokens: std::collections::BTreeMap<String, usize>,
}

impl TransportPolicy {
    /// Parse `invariants.transport`. Every key is required: a missing or invalid key returns
    /// the reason, and callers fail closed instead of inventing a default.
    pub fn from_policy(policy: &Value) -> Result<Self, String> {
        let t = policy
            .pointer("/invariants/transport")
            .ok_or("invariants.transport missing")?;
        let secs = |key: &str| -> Result<u64, String> {
            t.get(key)
                .and_then(Value::as_u64)
                .filter(|v| *v > 0)
                .ok_or(format!(
                    "invariants.transport.{key} must be a positive integer"
                ))
        };
        let base = secs("cooldown_base_s")?;
        let max = secs("cooldown_max_s")?;
        if max < base {
            return Err("invariants.transport.cooldown_max_s < cooldown_base_s".into());
        }
        let jitter = t
            .get("jitter_fraction")
            .and_then(Value::as_f64)
            .filter(|j| (0.0..1.0).contains(j))
            .ok_or("invariants.transport.jitter_fraction must be in [0,1)")?;
        let ceilings = t
            .get("context_ceiling_tokens")
            .and_then(Value::as_object)
            .ok_or("invariants.transport.context_ceiling_tokens missing")?;
        let mut context_ceiling_tokens = std::collections::BTreeMap::new();
        for name in ["persistent", "stateless"] {
            let v = ceilings
                .get(name)
                .and_then(Value::as_u64)
                .filter(|v| *v >= 1000)
                .ok_or(format!(
                    "invariants.transport.context_ceiling_tokens.{name} must be >= 1000"
                ))?;
            context_ceiling_tokens.insert(name.to_string(), v as usize);
        }
        Ok(Self {
            cooldown_base: Duration::from_secs(base),
            cooldown_max: Duration::from_secs(max),
            jitter_fraction: jitter,
            context_ceiling_tokens,
        })
    }

    /// Load from the active policy. `Err` carries why the transport block is unusable.
    pub fn load() -> Result<Self, String> {
        let policy = load_raw().ok_or("routing-policy.json not found or invalid")?;
        Self::from_policy(&policy)
    }

    /// Cooldown for the `streak`-th consecutive failure: base doubled per repeat, capped,
    /// then shortened by up to `jitter_fraction` using `unit` in [0,1).
    pub fn cooldown_for_streak(&self, streak: u32, unit: f64) -> Duration {
        let shift = streak.saturating_sub(1).min(16);
        let raw = self
            .cooldown_base
            .saturating_mul(1u32 << shift)
            .min(self.cooldown_max);
        raw.mul_f64(1.0 - self.jitter_fraction * unit.clamp(0.0, 1.0))
    }

    /// Compaction threshold for a transport (`persistent` or `stateless`).
    pub fn ceiling(&self, transport: &str) -> Option<usize> {
        self.context_ceiling_tokens.get(transport).copied()
    }
}

/// `invariants.compaction`: client-side context lifecycle. Read on every compaction decision and
/// every watchdog check, so an edited policy applies without a restart.
#[derive(Debug, Clone, PartialEq)]
pub struct CompactionPolicy {
    pub working_token_ceiling: usize,
    pub deep_reclaim_target_tokens: usize,
    /// Working-headroom trigger per transport class (`persistent`, `stateless`).
    pub working_trigger_ratio: std::collections::BTreeMap<String, f32>,
    /// Total-usage bound: auto-compaction always fires at or above it.
    pub safety_ceiling_ratio: f32,
    /// A compaction summarizing fewer tokens than this is low-yield and does not fire.
    pub min_reclaim_tokens: usize,
    /// Thrash breaker: this many applied compactions inside `thrash_window_rounds` trip it.
    pub max_compactions_per_window: usize,
    pub thrash_window_rounds: usize,
    /// Forward-progress watchdog bounds.
    pub max_nonprogress_rounds: usize,
    pub max_nonprogress_wall: Duration,
    /// Capability classes refused while the watchdog is tripped.
    pub watchdog_refuse: Vec<String>,
}

impl CompactionPolicy {
    /// Parse `invariants.compaction`. Every key is required; `Err` names the first bad key and
    /// callers fail closed to legacy behavior instead of inventing a default.
    pub fn from_policy(policy: &Value) -> Result<Self, String> {
        let c = policy
            .pointer("/invariants/compaction")
            .ok_or("invariants.compaction missing")?;
        let ratio = |v: Option<&Value>, key: &str| -> Result<f32, String> {
            v.and_then(Value::as_f64)
                .filter(|r| *r > 0.0 && *r < 1.0)
                .map(|r| r as f32)
                .ok_or(format!("invariants.compaction.{key} must be in (0,1)"))
        };
        let count = |ptr: &str| -> Result<u64, String> {
            c.pointer(ptr)
                .and_then(Value::as_u64)
                .filter(|v| *v > 0)
                .ok_or(format!(
                    "invariants.compaction{} must be a positive integer",
                    ptr.replace('/', ".")
                ))
        };
        let mut working_trigger_ratio = std::collections::BTreeMap::new();
        for name in ["persistent", "stateless"] {
            let key = format!("working_trigger_ratio.{name}");
            let r = ratio(c.pointer(&format!("/working_trigger_ratio/{name}")), &key)?;
            working_trigger_ratio.insert(name.to_string(), r);
        }
        let safety_ceiling_ratio = ratio(c.get("safety_ceiling_ratio"), "safety_ceiling_ratio")?;
        if working_trigger_ratio
            .values()
            .any(|r| *r >= safety_ceiling_ratio)
        {
            return Err(
                "invariants.compaction.safety_ceiling_ratio must exceed every working trigger"
                    .into(),
            );
        }
        let max_compactions_per_window = count("/thrash/max_compactions_per_window")? as usize;
        let thrash_window_rounds = count("/thrash/window_rounds")? as usize;
        if thrash_window_rounds <= max_compactions_per_window {
            return Err(
                "invariants.compaction.thrash.window_rounds must exceed max_compactions_per_window"
                    .into(),
            );
        }
        let watchdog_refuse: Vec<String> = c
            .pointer("/progress_watchdog/refuse")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .filter(|v: &Vec<String>| !v.is_empty())
            .ok_or("invariants.compaction.progress_watchdog.refuse must name capability classes")?;
        let working_token_ceiling = count("/working_token_ceiling")? as usize;
        let deep_reclaim_target_tokens = count("/deep_reclaim_target_tokens")? as usize;
        if deep_reclaim_target_tokens >= working_token_ceiling {
            return Err("invariants.compaction.deep_reclaim_target_tokens must be below working_token_ceiling".into());
        }
        Ok(Self {
            working_trigger_ratio,
            safety_ceiling_ratio,
            min_reclaim_tokens: count("/min_reclaim_tokens")? as usize,
            working_token_ceiling,
            deep_reclaim_target_tokens,
            max_compactions_per_window,
            thrash_window_rounds,
            max_nonprogress_rounds: count("/progress_watchdog/max_nonprogress_rounds")? as usize,
            max_nonprogress_wall: Duration::from_secs(count(
                "/progress_watchdog/max_nonprogress_wall_s",
            )?),
            watchdog_refuse,
        })
    }

    /// Load from the active policy. `Err` carries why the compaction block is unusable.
    pub fn load() -> Result<Self, String> {
        let policy = load_raw().ok_or("routing-policy.json not found or invalid")?;
        Self::from_policy(&policy)
    }

    /// Working trigger for a transport class; `persistent` or `stateless`.
    pub fn working_trigger(&self, transport_class: &str) -> Option<f32> {
        self.working_trigger_ratio.get(transport_class).copied()
    }
}

/// Empty final responses use the registry budget, never a compiled retry count.
#[derive(Debug, Clone, Copy)]
pub struct EmptyStopPolicy {
    pub max_empty_stop_retries: u32,
}

impl EmptyStopPolicy {
    pub fn from_policy(policy: &Value) -> Result<Self, String> {
        let retries = policy
            .pointer("/invariants/empty_stop/max_empty_stop_retries")
            .and_then(Value::as_u64)
            .filter(|value| *value <= u64::from(u32::MAX))
            .map(|value| value as u32)
            .ok_or(
                "invariants.empty_stop.max_empty_stop_retries must be an unsigned 32-bit integer",
            )?;
        Ok(Self {
            max_empty_stop_retries: retries,
        })
    }

    pub fn load() -> Result<Self, String> {
        Self::from_policy(&load_raw().ok_or("routing-policy.json not found or invalid")?)
    }
}

#[cfg(test)]
#[path = "routing_policy_tests.rs"]
mod tests;
