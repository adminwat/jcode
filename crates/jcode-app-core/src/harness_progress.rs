//! Forward-progress watchdog: a session that keeps calling tools without changing any state is
//! livelocked. Bounds come from `routing-policy.json` `invariants.compaction.progress_watchdog`;
//! a missing or invalid block fails closed to no watchdog (never a refusal on an invented bound).
//!
//! Progress is a successful file write/edit or a todo update. A non-progress round is a
//! successful-or-failed call to anything else. After `max_nonprogress_rounds` such calls, or
//! `max_nonprogress_wall_s` since the last progress, calls in the refused capability classes are
//! refused with an instruction to execute the pending step, until one progress call lands.

use jcode_base::routing_policy::{CompactionPolicy, telemetry};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const HOOK: &str = "compaction";

/// Tools whose successful call advances state.
const PROGRESS_TOOLS: &[&str] = &[
    "edit",
    "write",
    "multiedit",
    "apply_patch",
    "patch",
    "replace",
    "todo",
];

/// Runtime mapping of the policy's capability classes onto this harness's tool names; the policy
/// names classes only, so no tool vocabulary lives in it.
fn capability_class(tool: &str) -> Option<&'static str> {
    match tool {
        "agentgrep" | "grep" | "glob" | "ls" | "codesearch" | "session_search" | "read" => {
            Some("broad_discovery")
        }
        "subagent" | "swarm" => Some("subagent_spawn"),
        _ => None,
    }
}

#[derive(Debug)]
struct Watch {
    nonprogress: usize,
    last_progress: Instant,
    tripped: bool,
}

static WATCH: LazyLock<Mutex<HashMap<String, Watch>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn with<R>(session: &str, now: Instant, f: impl FnOnce(&mut Watch) -> R) -> R {
    let mut map = WATCH.lock().unwrap_or_else(|e| e.into_inner());
    f(map.entry(session.to_string()).or_insert(Watch {
        nonprogress: 0,
        last_progress: now,
        tripped: false,
    }))
}

/// Pure trip check, so the bound is testable without a clock or a policy file.
pub fn stalled(nonprogress: usize, since_progress: Duration, policy: &CompactionPolicy) -> bool {
    nonprogress >= policy.max_nonprogress_rounds || since_progress >= policy.max_nonprogress_wall
}

/// Refuse a call while the session is stalled. `Err` is the instruction returned to the model.
pub fn admit(session: &str, tool: &str, now: Instant) -> Result<(), String> {
    let Ok(policy) = CompactionPolicy::load() else {
        return Ok(());
    };
    let Some(class) = capability_class(tool) else {
        return Ok(());
    };
    if !policy.watchdog_refuse.iter().any(|c| c == class) {
        return Ok(());
    }
    with(session, now, |w| {
        if !stalled(w.nonprogress, now.duration_since(w.last_progress), &policy) {
            return Ok(());
        }
        if !w.tripped {
            w.tripped = true;
            telemetry(
                HOOK,
                json!({"event": "watchdog_tripped", "session_id": session, "tool": tool,
                       "class": class, "nonprogress_rounds": w.nonprogress,
                       "since_progress_s": now.duration_since(w.last_progress).as_secs()}),
            );
        }
        Err(format!(
            "FORWARD-PROGRESS WATCHDOG: {} tool calls ({}s) without a file edit or todo update. \
             '{tool}' ({class}) is refused until state advances. Execute the next pending step now \
             (edit, commit, run the ship command), or report the concrete blocker and stop. Do not \
             re-read or re-verify state you already established.",
            w.nonprogress,
            now.duration_since(w.last_progress).as_secs()
        ))
    })
}

/// Book-keeping after a call ran. A successful progress call clears the stall.
pub fn record(session: &str, tool: &str, succeeded: bool, now: Instant) {
    with(session, now, |w| {
        if succeeded && PROGRESS_TOOLS.contains(&tool) {
            if w.tripped {
                telemetry(
                    HOOK,
                    json!({"event": "watchdog_cleared", "session_id": session, "tool": tool,
                           "nonprogress_rounds": w.nonprogress}),
                );
            }
            *w = Watch {
                nonprogress: 0,
                last_progress: now,
                tripped: false,
            };
        } else {
            w.nonprogress += 1;
        }
    });
}

pub fn reset(session: &str) {
    WATCH
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(session);
}

/// The per-tool circuit breaker, then the watchdog: the single admission `Registry::execute` asks.
pub fn admit_all(session: &str, tool: &str) -> Result<(), String> {
    let now = Instant::now();
    crate::harness::admit_tool(session, tool, now)?;
    admit(session, tool, now)
}

/// Record a finished call and return the timestamp the breaker should use.
pub fn record_now<T, E>(session: &str, tool: &str, result: &Result<T, E>) -> Instant {
    let now = Instant::now();
    record(session, tool, result.is_ok(), now);
    now
}

#[cfg(test)]
#[path = "harness_progress_tests.rs"]
mod tests;
