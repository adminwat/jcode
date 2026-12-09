//! Persistent-transport state machine for `auto` mode, bounded by the routing policy's
//! `invariants.transport` block.
//!
//! persistent --failure--> degraded (+ cooldown) --cooldown expires--> probe persistent
//!   --success--> promoted (streak cleared)   --failure--> degraded (doubled, jittered cooldown)
//!
//! Every transition is one row in `hook-telemetry.jsonl` (`hook: "transport"`). Without a usable
//! policy block, auto mode fails closed to the stateless transport and says why, so a missing
//! policy can never silently re-enable compiled-in recovery bounds.

use jcode_base::routing_policy::{TransportPolicy, telemetry};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

pub(crate) const HOOK: &str = "transport";

/// Replace the server-side compaction threshold with `ceiling`, clamped to [1000, window]. Only
/// `context_management` changes: instructions, tools and input (the cached prompt prefix) are
/// untouched. No-op when native compaction is off for this request.
pub(crate) fn apply_transport_ceiling(request: &mut Value, ceiling: usize, context_window: usize) {
    if let Some(entry) = request
        .get_mut("context_management")
        .and_then(Value::as_array_mut)
        .and_then(|items| items.first_mut())
    {
        entry["compact_threshold"] = json!(ceiling.max(1000).min(context_window.max(1000)));
    }
}

/// Plan one request's transports. In auto mode the routing policy's transport block bounds it;
/// without that block auto fails closed to the stateless transport (reason in the ledger).
/// Returns (policy, use persistent, persistent request, stateless request); the two requests
/// differ only in their per-transport compaction ceiling.
pub(crate) fn plan(
    provider: &crate::OpenAIProvider,
    model: &str,
    mode: crate::OpenAITransportMode,
    mut request: Value,
) -> (Option<TransportPolicy>, bool, Value, Value) {
    use crate::OpenAITransportMode as M;
    use jcode_provider_core::Provider as _;
    let auto = matches!(mode, M::Auto);
    let prefer_persistent = match mode {
        M::HTTPS => false,
        M::WebSocket => true,
        M::Auto => crate::OpenAIProvider::should_prefer_websocket(model),
    };
    let ceil = |r: &mut Value, c| apply_transport_ceiling(r, c, provider.context_window());
    let policy = (prefer_persistent && auto)
        .then(|| resolve(model))
        .flatten();
    let use_persistent = prefer_persistent && (policy.is_some() || !auto);
    let mut stateless = request.clone();
    if let Some(p) = policy.as_ref() {
        if let Some(c) = p.ceiling("persistent") {
            ceil(&mut request, c);
        }
        stateless = request.clone();
        if let Some(c) = p.ceiling("stateless") {
            ceil(&mut stateless, c);
        }
    }
    (policy, use_persistent, request, stateless)
}

/// Resolve the active transport policy for an auto-mode request. `None` fails closed to https;
/// the reason is logged and written to the ledger here.
pub(crate) fn resolve(model: &str) -> Option<TransportPolicy> {
    match TransportPolicy::load() {
        Ok(policy) => Some(policy),
        Err(reason) => {
            jcode_base::logging::warn(&format!(
                "OpenAI auto transport fails closed to https for model='{model}': {reason}"
            ));
            telemetry(
                HOOK,
                json!({"event": "policy_unavailable", "model": model, "reason": reason,
                       "transport": "stateless"}),
            );
            None
        }
    }
}

/// Jitter unit in [0,1). Only spreads concurrent re-probes, so a time-seeded hash suffices.
fn jitter_unit(model: &str) -> f64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write(model.as_bytes());
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    );
    (h.finish() >> 11) as f64 / (1u64 << 53) as f64
}

/// Persistent transport failed: record the streak, set a policy-bounded cooldown, and write
/// `degraded` and `cooldown` rows.
pub(crate) async fn degraded(
    policy: &TransportPolicy,
    cooldowns: &Arc<RwLock<HashMap<String, Instant>>>,
    streaks: &Arc<RwLock<HashMap<String, u32>>>,
    model: &str,
    reason: &str,
) -> (u32, Duration) {
    let unit = jitter_unit(model);
    let (streak, cooldown) = jcode_provider_openai::websocket_health::record_websocket_fallback(
        cooldowns,
        streaks,
        model,
        |streak| policy.cooldown_for_streak(streak, unit),
    )
    .await;
    telemetry(
        HOOK,
        json!({"event": "degraded", "model": model, "reason": reason, "streak": streak,
               "from": "persistent", "to": "stateless"}),
    );
    telemetry(
        HOOK,
        json!({"event": "cooldown", "model": model, "streak": streak,
               "cooldown_ms": cooldown.as_millis() as u64,
               "cooldown_base_s": policy.cooldown_base.as_secs(),
               "cooldown_max_s": policy.cooldown_max.as_secs(),
               "jitter_fraction": policy.jitter_fraction}),
    );
    (streak, cooldown)
}

/// Persistent transport succeeded. When it clears a non-zero streak, the model was degraded and
/// is now re-promoted: write a `promoted` row. Steady-state successes write nothing.
pub(crate) async fn succeeded(
    cooldowns: &Arc<RwLock<HashMap<String, Instant>>>,
    streaks: &Arc<RwLock<HashMap<String, u32>>>,
    model: &str,
) -> u32 {
    let cleared = jcode_provider_openai::websocket_health::record_websocket_success(
        cooldowns, streaks, model,
    )
    .await;
    if cleared > 0 {
        telemetry(
            HOOK,
            json!({"event": "promoted", "model": model, "cleared_streak": cleared,
                   "from": "stateless", "to": "persistent"}),
        );
    }
    cleared
}
