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
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

pub(crate) const HOOK: &str = "transport";

/// Resolve the active transport policy for an auto-mode request. `Err` is the fail-closed
/// reason, already written to the ledger.
pub(crate) fn resolve(model: &str) -> Result<TransportPolicy, String> {
    TransportPolicy::load().inspect_err(|reason| {
        jcode_base::logging::warn(&format!(
            "OpenAI auto transport fails closed to https for model='{model}': {reason}"
        ));
        telemetry(
            HOOK,
            json!({"event": "policy_unavailable", "model": model, "reason": reason,
                   "transport": "stateless"}),
        );
    })
}

/// Jitter unit in [0,1). Only spreads concurrent re-probes, so a time-seeded hash suffices.
fn jitter_unit(model: &str) -> f64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write(model.as_bytes());
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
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
    connection: &str,
) -> u32 {
    let cleared = jcode_provider_openai::websocket_health::record_websocket_success(
        cooldowns, streaks, model,
    )
    .await;
    if cleared > 0 {
        telemetry(
            HOOK,
            json!({"event": "promoted", "model": model, "cleared_streak": cleared,
                   "from": "stateless", "to": "persistent", "connection": connection}),
        );
    }
    cleared
}
