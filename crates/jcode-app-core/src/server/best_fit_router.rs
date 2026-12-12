//! Best-fit model routing driven by one declarative policy file
//! (`routing-policy.json`, see waterlux-claude-config). Provider-, model- and
//! family-agnostic: every decision reads live `ModelRoute` metadata only.

use jcode_provider_core::{ModelRoute, RouteBillingKind};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::net::ToSocketAddrs;

#[derive(Debug, Clone, serde::Deserialize)]
struct ModelCapabilityPolicy {
    approved: bool,
    deprecated: bool,
    provider: String,
    model: String,
    purpose: String,
    capabilities: Vec<String>,
    task_profiles: Vec<String>,
    supported_effort_levels: Vec<String>,
    context_window: u64,
}

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[cfg(test)]
pub(crate) const PARENT_TIER: &str = "deep_architecture";
#[cfg(test)]
pub(crate) const SWARM_TIER: &str = "parallel_shard";
#[cfg(test)]
pub(crate) const CODE_TIER: &str = "code_execution";
#[cfg(test)]
pub(crate) const LOCAL_TIER: &str = "lightweight_local";
#[cfg(test)]
pub(crate) const ALL_TIERS: [&str; 4] = [PARENT_TIER, CODE_TIER, SWARM_TIER, LOCAL_TIER];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Billing {
    Oauth,
    Subscription,
    Local,
    MeteredApproved,
    Metered,
    Browser,
    Unknown,
}

impl Billing {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Oauth => "oauth",
            Self::Subscription => "subscription",
            Self::Local => "local",
            Self::MeteredApproved => "metered_approved",
            Self::Metered => "metered",
            Self::Browser => "browser",
            Self::Unknown => "unknown",
        }
    }
}

/// Built-in read-only phrases, used when the policy lists none.
const DEFAULT_READ_ONLY_MARKERS: [&str; 9] = [
    "do not edit",
    "don't edit",
    "do not modify",
    "don't modify",
    "do not write",
    "read-only",
    "read only",
    "no edits",
    "without editing",
];

/// Word-start match, so "fix" hits "fixes" but never "prefix".
fn has_word(hay: &str, word: &str) -> bool {
    hay.match_indices(word).any(|(i, _)| {
        !hay[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    })
}

/// Phase-aware effort and the hierarchical step budget: the "how much" half of routing.
#[path = "best_fit_router_budget.rs"]
mod budget;
#[cfg(test)]
pub(crate) use budget::QuotaFixture;
#[cfg(test)]
use budget::{SPAWN_CAPABILITY, SPAWN_STEP_UNIT, TOOL_CALL_STEP_UNIT, TURN_STEP_UNIT, pool_key};
pub(crate) use budget::{account_remaining_quota, gate_spawn, meter_turn};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpawnClass<'a> {
    pub tier: &'a str,
    pub mutating: bool,
    pub reason: String,
    pub files: Vec<String>,
}

#[derive(Clone)]
pub(crate) struct Policy {
    raw: Value,
    models: HashMap<(String, String), ModelCapabilityPolicy>,
    authenticated_accounts: Vec<AuthenticatedAccount>,
}

#[derive(Clone)]
struct AuthenticatedAccount {
    method: String,
    label: String,
    active: bool,
    #[cfg(test)]
    plan: String,
    headroom: Option<f64>,
}

fn strs(v: &Value, ptr: &str) -> Vec<String> {
    match v.pointer(ptr).and_then(Value::as_array) {
        Some(a) => a
            .iter()
            .filter_map(|s| s.as_str().map(str::to_lowercase))
            .collect(),
        None => Vec::new(),
    }
}

/// Policy discovery is shared with the provider transports: see
/// [`jcode_base::routing_policy::policy_path`].
pub(crate) use jcode_base::routing_policy::policy_path;

#[path = "best_fit_router_policy.rs"]
mod policy;

pub(crate) fn route_id(r: &ModelRoute) -> String {
    format!("{}@{}", r.model, r.api_method)
}

/// Provider profiles the operator marked `metered_approved = true`.
/// Read raw from config.toml (`[providers.<name>] metered_approved = true`) so the
/// typed provider config stays untouched; unknown keys are ignored there.
pub(crate) fn approved_profiles() -> HashSet<String> {
    let Some(path) = crate::config::Config::path() else {
        return HashSet::new();
    };
    match std::fs::read_to_string(path) {
        Ok(text) => approved_from_toml(&text),
        Err(_) => HashSet::new(), // no config file: nothing is approved
    }
}

pub(crate) fn approved_from_toml(text: &str) -> HashSet<String> {
    let Ok(doc) = text.parse::<toml::Table>() else {
        return HashSet::new();
    };
    doc.get("providers")
        .and_then(|p| p.as_table())
        .into_iter()
        .flatten()
        .filter(|(_, v)| {
            ["metered_approved", "metered-approved"]
                .iter()
                .any(|k| v.get(*k).and_then(toml::Value::as_bool) == Some(true))
        })
        .map(|(k, _)| k.to_lowercase())
        .collect()
}

/// `<2s` TCP connect to the first `http(s)://host:port` in the route detail.
pub(crate) fn local_probe(route: &ModelRoute) -> bool {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, bool)>>> = OnceLock::new();
    let Some(addr) = route.detail.split_whitespace().find_map(|w| {
        let rest = w
            .trim_matches(|c| c == '(' || c == ')' || c == ';' || c == ',')
            .split_once("://")?
            .1;
        let hostport = rest.split('/').next()?;
        Some(if hostport.contains(':') {
            hostport.to_string()
        } else {
            format!("{hostport}:80")
        })
    }) else {
        return false;
    };
    let cache = CACHE.get_or_init(Default::default);
    let cached = match cache.lock() {
        Ok(c) => c.get(&addr).copied(),
        Err(_) => None,
    };
    if let Some((at, ok)) = cached
        && at.elapsed() < Duration::from_secs(30)
    {
        return ok;
    }
    // `localhost` resolves to ::1 first while many local servers bind only 127.0.0.1.
    let ok = match addr.to_socket_addrs() {
        Ok(a) => a
            .into_iter()
            .any(|sa| std::net::TcpStream::connect_timeout(&sa, Duration::from_secs(2)).is_ok()),
        Err(_) => false, // unresolvable host counts as cold
    };
    if let Ok(mut c) = cache.lock() {
        c.insert(addr, (Instant::now(), ok));
    }
    ok
}

type PinKey = (String, String);
/// (pinned route id, route id -> unix s until which it stays excluded after step-down)
type PinState = (String, HashMap<String, u64>);
fn pins() -> &'static Mutex<HashMap<PinKey, PinState>> {
    static PINS: OnceLock<Mutex<HashMap<PinKey, PinState>>> = OnceLock::new();
    PINS.get_or_init(Default::default)
}

/// Live (unexpired) step-down exclusions for a session/tier. Dropping expired
/// entries here is what lets a route stepped down for one 429 come back.
fn live_exclusions(entry: &mut PinState) -> HashSet<String> {
    let now = now_s();
    entry.1.retain(|_, until| *until > now);
    entry.1.keys().cloned().collect()
}

/// Sticky best-fit pick: reuse the session's pinned route for this tier while it
/// stays eligible, so mid-session dispatches never invalidate the KV cache.
/// Single-tier form of [`dispatch`], kept for the pin/step-down tests.
#[cfg(test)]
pub(crate) fn pick(
    policy: &Policy,
    session_id: &str,
    tier: &str,
    routes: &[ModelRoute],
    probe: &dyn Fn(&ModelRoute) -> bool,
) -> Option<(ModelRoute, Billing, bool)> {
    let approved = approved_profiles();
    let key = (session_id.to_string(), tier.to_string());
    let Ok(mut map) = pins().lock() else {
        return None;
    };
    let entry = map
        .entry(key)
        .or_insert_with(|| (String::new(), HashMap::new()));
    let excluded = live_exclusions(entry);
    let ranked = policy.rank(tier, routes, &approved, (0, &[]), &excluded, probe);
    if let Some((r, b)) = ranked.iter().find(|(r, _)| route_id(r) == entry.0) {
        return Some(((*r).clone(), *b, true));
    }
    let (r, b) = ranked.first()?;
    entry.0 = route_id(r);
    Some(((*r).clone(), *b, false))
}

/// Step down: drop the pin and exclude the failed route, on a policy-listed reason.
pub(crate) fn step_down(policy: &Policy, session_id: &str, tier: &str, reason: &str) -> bool {
    if !policy
        .step_down_on()
        .iter()
        .any(|r| r == &reason.to_lowercase())
    {
        return false;
    }
    let Ok(mut map) = pins().lock() else {
        return false;
    };
    let Some(entry) = map.get_mut(&(session_id.to_string(), tier.to_string())) else {
        return false;
    };
    let max = policy
        .raw
        .pointer("/stickiness/max_step_downs")
        .and_then(Value::as_u64)
        .unwrap_or(3);
    if live_exclusions(entry).len() as u64 >= max || entry.0.is_empty() {
        return false;
    }
    let failed = std::mem::take(&mut entry.0);
    let ttl = policy.num("/stickiness/exclusion_ttl_s").unwrap_or(600);
    entry.1.insert(failed, now_s() + ttl);
    true
}

/// Map a provider error string onto a policy step-down reason.
pub(crate) fn step_down_reason(err: &str) -> Option<&'static str> {
    let e = err.to_lowercase();
    if e.contains("429") || e.contains("rate limit") {
        Some("429")
    } else if e.contains("quota")
        || e.contains("usage limit")
        || e.contains("cap") && e.contains("exhaust")
    {
        Some("cap_exhausted")
    } else if e.contains("timed out") || e.contains("timeout") {
        Some("timeout")
    } else {
        None
    }
}

pub(crate) fn telemetry(event: Value) {
    jcode_base::routing_policy::telemetry("best_fit_router", event);
}

/// Cross-process router state shared by every jcode window:
/// `~/.jcode/state/router-state.json`, guarded by an flock on a sibling lock file.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize, PartialEq)]
pub(crate) struct SharedState {
    /// local route id -> (holder pid, lease expiry unix s) for max_concurrent_local.
    /// Released by `LocalSlot::drop` when the worker finishes; the lease only
    /// recovers slots from crashed processes.
    #[serde(default)]
    pub local_slots: HashMap<String, (u32, u64)>,
    /// route id -> unix seconds until which the breaker is open
    #[serde(default)]
    pub breakers: HashMap<String, u64>,
    /// session id -> metered tokens dispatched
    #[serde(default)]
    pub metered_tokens: HashMap<String, u64>,
    /// ROOT session id -> unit name -> units spent by that whole session tree.
    /// Keyed by the root, not the agent, so N parallel workers share one pool
    /// instead of each getting its own (`shared_state.step_pool_scope`).
    #[serde(default)]
    pub steps: HashMap<String, HashMap<String, u64>>,
    /// session id -> (routed model spec, route id) the user picked by hand.
    /// Wins over automatic routing and tier classification until its route's
    /// breaker opens; restored automatically once that cooldown expires.
    #[serde(default)]
    pub manual_pins: HashMap<String, (String, String)>,
    /// route id -> (consecutive trips, unix s of the last trip) for exponential
    /// backoff; an entry older than the backoff window resets to one trip.
    #[serde(default)]
    pub trips: HashMap<String, (u32, u64)>,
    /// session id -> (trigger, routed model spec, unix s) of the last switch.
    /// Every model change records one of `manual_pin`, `tier_route`,
    /// `rate_limit_429`, `cooldown_recovered`: no switch is silent.
    #[serde(default)]
    pub last_trigger: HashMap<String, (String, String, u64)>,
}

/// Record why `session_id` is now on `spec`, in shared state and telemetry.
pub(crate) fn record_trigger(session_id: &str, trigger: &str, spec: &str) {
    with_state(|st| {
        st.last_trigger.insert(
            session_id.to_string(),
            (trigger.to_string(), spec.to_string(), now_s()),
        )
    });
    telemetry(serde_json::json!({
        "event": "model_switch", "session_id": session_id, "trigger": trigger, "route": spec,
    }));
}

/// `(trigger, spec)` of the session's last recorded switch.
pub(crate) fn last_trigger(session_id: &str) -> Option<(String, String)> {
    with_state(|st| {
        st.last_trigger
            .get(session_id)
            .map(|(t, s, _)| (t.clone(), s.clone()))
    })
    .flatten()
}

/// Record a manual pick for `session_id`.
pub(crate) fn set_manual_pin(session_id: &str, spec: &str, route: &str) {
    with_state(|st| {
        st.manual_pins.insert(
            session_id.to_string(),
            (spec.to_string(), route.to_string()),
        )
    });
}

pub(crate) fn clear_manual_pin(session_id: &str) {
    with_state(|st| st.manual_pins.remove(session_id));
}

/// `(spec, route id, breaker cooldown_until)` of the session's manual pin.
pub(crate) fn manual_pin(session_id: &str) -> Option<(String, String, Option<u64>)> {
    with_state(|st| {
        st.manual_pins
            .get(session_id)
            .map(|(s, r)| (s.clone(), r.clone(), st.breakers.get(r).copied()))
    })
    .flatten()
}

/// Open the pinned route's breaker so an explicit throttle can fall back.
#[cfg(test)]
pub(crate) fn throttle_pin(policy: &Policy, route: &str) -> Option<u64> {
    with_state(|st| match st.breakers.get(route) {
        Some(until) => *until,
        None => open_breaker(policy, st, route),
    })
}

/// Open `route`'s breaker with exponential backoff: the nth consecutive trip
/// inside `backoff.max_cooldown_s` waits `cooldown_s * factor^(n-1)`, capped.
fn open_breaker(policy: &Policy, st: &mut SharedState, route: &str) -> u64 {
    let now = now_s();
    let base = policy
        .num("/invariants/circuit_breaker/cooldown_s")
        .unwrap_or(120);
    let factor = policy
        .num("/invariants/circuit_breaker/backoff/factor")
        .unwrap_or(1)
        .max(1);
    let cap = policy
        .num("/invariants/circuit_breaker/backoff/max_cooldown_s")
        .unwrap_or(base)
        .max(base);
    let n = match st.trips.get(route) {
        Some((n, last)) if now.saturating_sub(*last) <= cap => n + 1,
        _ => 1,
    };
    st.trips.insert(route.to_string(), (n, now));
    let cooldown = base
        .saturating_mul(factor.saturating_pow(n.saturating_sub(1)))
        .min(cap);
    let until = now + cooldown;
    st.breakers.insert(route.to_string(), until);
    until
}

/// Status text: `Pinned: X`, `Auto (<tier>): X`, or
/// `Throttled (X, resets HH:MM:SS) -> Fallback: Y`.
pub(crate) fn selection_status(session_id: &str, current: &str, tier: &str) -> String {
    match manual_pin(session_id) {
        Some((spec, _, Some(until))) if spec != current => {
            let at = chrono::DateTime::from_timestamp(until as i64, 0).map_or_else(
                || "?".to_string(),
                |t| {
                    t.with_timezone(&chrono::Local)
                        .format("%H:%M:%S")
                        .to_string()
                },
            );
            format!("Throttled ({spec}, resets {at}) -> Fallback: {current}")
        }
        Some((spec, _, _)) if spec == current => format!("Pinned: {current}"),
        _ => format!("Auto ({tier}): {current}"),
    }
}

fn now_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    // kill(pid, 0): 0 = alive, EPERM = alive but not ours.
    let alive = unsafe { ::libc::kill(pid as ::libc::pid_t, 0) == 0 };
    alive || std::io::Error::last_os_error().raw_os_error() == Some(::libc::EPERM)
}

// shortcut: no liveness probe off unix; slots still expire with their lease.
#[cfg(not(unix))]
fn pid_alive(_pid: u32) -> bool {
    true
}

/// `JCODE_ROUTER_STATE` wins, then `<jcode_dir>/state/router-state.json` where
/// `jcode_dir` honors `JCODE_HOME`, so a sandboxed test home never leaks pins
/// into the operator's real `~/.jcode` (measured 2026-11-27: three fixture
/// sessions in the live file).
pub(crate) fn state_path() -> Option<std::path::PathBuf> {
    match std::env::var("JCODE_ROUTER_STATE") {
        Ok(p) if !p.is_empty() => Some(p.into()),
        _ => match crate::storage::jcode_dir() {
            Ok(h) => Some(h.join("state/router-state.json")),
            Err(e) => {
                crate::logging::warn(&format!("router-state: no jcode dir: {e}"));
                None
            }
        },
    }
}

/// Run `f` on the shared state under an exclusive flock; drops dead-pid slots
/// and expired breakers first. `None` when the state file is unreachable.
pub(crate) fn with_state<T>(f: impl FnOnce(&mut SharedState) -> T) -> Option<T> {
    let path = state_path()?;
    if let Some(dir) = path.parent()
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        crate::logging::warn(&format!("router-state dir: {e}"));
    }
    let lock = match std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))
    {
        Ok(f) => f,
        Err(e) => {
            crate::logging::warn(&format!("router-state lock: {e}"));
            return None;
        }
    };
    if let Err(e) = lock.lock() {
        crate::logging::warn(&format!("router-state flock: {e}"));
        return None;
    }
    // A corrupt or missing file starts fresh; the lock still serializes writers.
    let mut st: SharedState = match std::fs::read_to_string(&path) {
        Ok(t) => match serde_json::from_str(&t) {
            Ok(st) => st,
            Err(e) => {
                crate::logging::warn(&format!("router-state corrupt, resetting: {e}"));
                SharedState::default()
            }
        },
        Err(_) => SharedState::default(), // first use: no file yet
    };
    let now = now_s();
    st.local_slots
        .retain(|_, (pid, until)| *until > now && pid_alive(*pid));
    st.breakers.retain(|_, until| *until > now);
    let out = f(&mut st);
    let tmp = path.with_extension("tmp");
    let written = serde_json::to_vec_pretty(&st)
        .map_err(std::io::Error::other)
        .and_then(|b| std::fs::write(&tmp, b))
        .and_then(|_| std::fs::rename(&tmp, &path));
    if let Err(e) = written {
        crate::logging::warn(&format!("router-state write failed: {e}"));
    }
    drop(lock); // closing the file releases the lock
    Some(out)
}

impl Policy {
    fn breaker_reasons(&self) -> Vec<String> {
        strs(&self.raw, "/invariants/circuit_breaker/on")
    }

    /// Open the cross-process breaker for `route` on a listed reason (429/timeout).
    pub(crate) fn trip(&self, route: &str, reason: &str) -> bool {
        if !self
            .breaker_reasons()
            .iter()
            .any(|r| r == &reason.to_lowercase())
        {
            return false;
        }
        with_state(|st| open_breaker(self, st, route)).is_some()
    }

    fn max_local(&self) -> usize {
        self.tier_names()
            .filter_map(|tier| self.num(&format!("/tiers/{tier}/max_concurrent_local")))
            .max()
            .unwrap_or(1) as usize
    }

    fn budget(&self) -> Option<u64> {
        self.num("/invariants/budget/max_session_metered_tokens")
    }

    fn over_budget_allowed(&self, b: Billing) -> bool {
        strs(&self.raw, "/invariants/budget/over_budget_billing")
            .iter()
            .any(|x| x == b.as_str())
    }

    /// Env override for a tier: `JCODE_ROUTE_TIER_MODEL_<TIER>` (upper-case tier).
    pub(crate) fn env_override(&self, tier: &str) -> Option<String> {
        let prefix = self
            .raw
            .pointer("/invariants/env_override")
            .and_then(Value::as_str)
            .unwrap_or("JCODE_ROUTE_TIER_MODEL_")
            .trim_end_matches("<TIER>");
        match std::env::var(format!("{prefix}{}", tier.to_uppercase())) {
            Ok(v) if !v.trim().is_empty() => Some(v),
            _ => None, // unset or blank: no override
        }
    }
}

/// Live catalog with a policy TTL (`invariants.catalog.list_models_ttl_s`, 60s):
/// reuse `cached` routes for `key` until stale, else store `fresh`.
pub(crate) fn catalog_ttl(
    policy: &Policy,
    key: &str,
    fresh: impl FnOnce() -> Vec<ModelRoute>,
) -> Vec<ModelRoute> {
    type Catalog = Mutex<HashMap<String, (Instant, Vec<ModelRoute>)>>;
    static CAT: OnceLock<Catalog> = OnceLock::new();
    let ttl = Duration::from_secs(
        policy
            .num("/invariants/catalog/list_models_ttl_s")
            .unwrap_or(60),
    );
    let cat = CAT.get_or_init(Default::default);
    if let Ok(c) = cat.lock()
        && let Some((at, r)) = c.get(key)
        && at.elapsed() < ttl
    {
        return r.clone();
    }
    let routes = fresh();
    if let Ok(mut c) = cat.lock() {
        c.insert(key.to_string(), (Instant::now(), routes.clone()));
    }
    routes
}

/// RAII hold on a `max_concurrent_local` slot: dropping it frees the slot in
/// the shared state file (only if this process still holds it).
#[derive(Debug)]
pub(crate) struct LocalSlot {
    route: String,
    pid: u32,
}

impl Drop for LocalSlot {
    fn drop(&mut self) {
        let released = with_state(|st| {
            if st
                .local_slots
                .get(&self.route)
                .is_some_and(|s| s.0 == self.pid)
            {
                st.local_slots.remove(&self.route);
                true
            } else {
                false
            }
        });
        if released == Some(true) {
            telemetry(serde_json::json!({"event": "local_slot_release", "route": self.route}));
        }
    }
}

/// Slots claimed at dispatch, first keyed by coordinator (before the worker
/// id exists), then by worker session once `bind_local_slot` runs.
fn slot_holders() -> &'static Mutex<HashMap<String, LocalSlot>> {
    static H: OnceLock<Mutex<HashMap<String, LocalSlot>>> = OnceLock::new();
    H.get_or_init(Default::default)
}

fn pending_key(coordinator: &str) -> String {
    format!("pending:{coordinator}")
}

/// Move the coordinator's freshly claimed slot onto the spawned worker.
pub(crate) fn bind_local_slot(coordinator: &str, worker: &str) {
    if let Ok(mut h) = slot_holders().lock()
        && let Some(slot) = h.remove(&pending_key(coordinator))
    {
        h.insert(worker.to_string(), slot);
    }
}

/// Worker finished/stopped/removed: drop its slot (no-op when it holds none).
pub(crate) fn release_local_slot(worker: &str) {
    let slot = match slot_holders().lock() {
        Ok(mut h) => h.remove(worker),
        Err(_) => None, // poisoned map: the lease TTL recovers the slot
    };
    drop(slot); // outside the map lock: Drop takes the file lock
}

/// Outcome of a tiered dispatch.
#[derive(Debug, Clone)]
pub(crate) struct Dispatch<'a> {
    pub route: ModelRoute,
    pub billing: Billing,
    pub tier: &'a str,
    pub requested_tier: &'a str,
    pub sticky: bool,
    pub over_budget: bool,
    pub payload_tokens: u64,
}

/// The `swarm_dispatch` telemetry row: `reason`, `mutating`, `files` are never null.
pub(crate) fn dispatch_event(
    session_id: &str,
    class: &SpawnClass,
    picked: Option<&Dispatch>,
    elapsed: Duration,
) -> Value {
    let reason = match picked {
        Some(d) if d.tier != class.tier => format!("{};spilled_to:{}", class.reason, d.tier),
        Some(_) => class.reason.clone(),
        None => format!("{};no_eligible_route", class.reason),
    };
    serde_json::json!({
        "event": "swarm_dispatch",
        "session_id": session_id,
        "source": "routing-policy.json",
        "requested_tier": picked.map_or(class.tier, |d| d.requested_tier),
        "tier": picked.map(|d| d.tier),
        "route": picked.map(|d| route_id(&d.route)),
        "billing": picked.map(|d| d.billing.as_str()),
        "sticky": picked.map(|d| d.sticky),
        "over_budget": picked.map(|d| d.over_budget),
        "payload_tokens": picked.map(|d| d.payload_tokens),
        "reason": reason,
        "mutating": class.mutating,
        "files": class.files,
        "ms": elapsed.as_millis() as u64,
    })
}

/// Registry-defined dispatch: classify the spawn prompt, apply breakers, budget,
/// local slot limits and payload escalation, spilling a full/cold local tier
/// to its `spill_to` tier. Records slot holder pid and metered spend.
pub(crate) fn dispatch<'a>(
    policy: &'a Policy,
    session_id: &str,
    prompt: &str,
    routes: &[ModelRoute],
    probe: &dyn Fn(&ModelRoute) -> bool,
    pid: u32,
) -> Option<Dispatch<'a>> {
    let requested_tier = policy.classify_spawn(prompt);
    let payload_tokens = policy.estimate_tokens(prompt);
    let approved = approved_profiles();
    let max_local = policy.max_local();
    let mut claimed = None;
    // A live manual pin beats tier classification for this session.
    if let Some((_, pin, _)) = manual_pin(session_id)
        && let Some(r) = routes
            .iter()
            .find(|r| route_id(r) == pin && policy.registry_approved(r))
    {
        let billing = policy.classify(r, &approved);
        return Some(Dispatch {
            route: r.clone(),
            billing,
            tier: requested_tier,
            requested_tier,
            sticky: true,
            over_budget: false,
            payload_tokens,
        });
    }
    let out = with_state(|st| {
        let spent = st.metered_tokens.get(session_id).copied().unwrap_or(0);
        let over_budget = policy
            .budget()
            .is_some_and(|cap| spent + payload_tokens > cap);
        let open: HashSet<String> = st.breakers.keys().cloned().collect();
        let held = st.local_slots.len();
        let mut tier = requested_tier;
        let mut visited = HashSet::new();
        loop {
            if !visited.insert(tier) {
                return None;
            }
            let mut excluded = open.clone();
            if let Ok(mut map) = pins().lock()
                && let Some(entry) = map.get_mut(&(session_id.to_string(), tier.to_string()))
            {
                excluded.extend(live_exclusions(entry));
            }
            let ranked = policy.rank(
                tier,
                routes,
                &approved,
                (payload_tokens, &[]),
                &excluded,
                probe,
            );
            let pinned = match pins().lock() {
                Ok(m) => m
                    .get(&(session_id.to_string(), tier.to_string()))
                    .map(|p| p.0.clone()),
                Err(_) => None, // poisoned pin map: no sticky preference
            };
            let ok = |(r, b): &&(&ModelRoute, Billing)| {
                (!over_budget || policy.over_budget_allowed(*b))
                    && (*b != Billing::Local
                        || held < max_local
                        || st.local_slots.get(&route_id(r)).is_some_and(|s| s.0 == pid))
            };
            let pick = ranked
                .iter()
                .filter(ok)
                .find(|(r, _)| Some(route_id(r)) == pinned)
                .map(|x| (*x, true))
                .or_else(|| ranked.iter().find(ok).map(|x| (*x, false)));
            if let Some(((r, b), sticky)) = pick {
                if let Ok(mut m) = pins().lock() {
                    m.entry((session_id.to_string(), tier.to_string()))
                        .or_insert_with(|| (String::new(), HashMap::new()))
                        .0 = route_id(r);
                }
                if b == Billing::Local {
                    let lease = policy
                        .num("/invariants/shared_state/local_lease_s")
                        .unwrap_or(600);
                    st.local_slots.insert(route_id(r), (pid, now_s() + lease));
                    claimed = Some(LocalSlot {
                        route: route_id(r),
                        pid,
                    });
                }
                if matches!(b, Billing::MeteredApproved | Billing::Metered) {
                    *st.metered_tokens.entry(session_id.to_string()).or_default() += payload_tokens;
                }
                return Some(Dispatch {
                    route: r.clone(),
                    billing: b,
                    tier,
                    requested_tier,
                    sticky,
                    over_budget,
                    payload_tokens,
                });
            }
            tier = policy.spill_to(tier)?;
        }
    })
    .flatten();
    // Register after the state lock is released; a replaced pending slot drops here.
    if let Some(slot) = claimed {
        let prev = match slot_holders().lock() {
            Ok(mut h) => h.insert(pending_key(session_id), slot),
            Err(_) => None, // poisoned map: the lease TTL recovers the slot
        };
        drop(prev);
    }
    out
}

pub(crate) fn empty_stop_failover(
    routes: &[ModelRoute],
    current_model: &str,
    current_api_method: Option<&str>,
    excluded: &HashSet<String>,
) -> Option<ModelRoute> {
    empty_stop_failover_with_policy(
        &Policy::load()?,
        routes,
        current_model,
        current_api_method,
        excluded,
    )
}

fn empty_stop_failover_with_policy(
    policy: &Policy,
    routes: &[ModelRoute],
    current_model: &str,
    current_api_method: Option<&str>,
    excluded: &HashSet<String>,
) -> Option<ModelRoute> {
    let mut matching = routes.iter().filter(|r| {
        r.model == current_model && current_api_method.is_none_or(|m| m == r.api_method)
    });
    let current = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    let failure_key = |route: &ModelRoute| {
        if policy.requires_authenticated() {
            jcode_provider_core::route_pool_key(&route.api_method)
                .unwrap_or_else(|| route.api_method.clone())
        } else {
            route.provider.clone()
        }
    };
    let failed_providers: HashSet<String> = routes
        .iter()
        .filter(|r| excluded.contains(&route_id(r)))
        .map(&failure_key)
        .chain(std::iter::once(failure_key(current)))
        .collect();
    policy
        .failover_routes(current, routes)
        .into_iter()
        .find(|route| {
            !excluded.contains(&route_id(route)) && !failed_providers.contains(&failure_key(route))
        })
}

#[cfg(test)]
#[path = "best_fit_router_tests.rs"]
mod tests;
