use super::super::*;
use crate::message::{ContentBlock, Message, Role};
use jcode_compaction_core::headroom::HeadroomDecision;

fn msg(chars: usize) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: "x".repeat(chars),
            cache_control: None,
        }],
        timestamp: None,
        tool_duration_ms: None,
    }
}

fn policy(min_reclaim: u64) -> serde_json::Value {
    serde_json::json!({"invariants": {"compaction": {
        "working_trigger_ratio": {"persistent": 0.8, "stateless": 0.7},
            "safety_ceiling_ratio": 0.9,
            "working_token_ceiling": 140000,
            "deep_reclaim_target_tokens": 18000,
        "min_reclaim_tokens": min_reclaim,
        "thrash": {"window_rounds": 12, "max_compactions_per_window": 2},
        "progress_watchdog": {"max_nonprogress_rounds": 60, "max_nonprogress_wall_s": 3600,
                              "refuse": ["broad_discovery"]}
    }}})
}

/// Run `f` with `JCODE_ROUTING_POLICY` pointing at `doc` (or at a missing file when None) and
/// `JCODE_HOME` at a temp dir, so the live policy and ledger are never touched.
fn with_policy<R>(doc: Option<serde_json::Value>, f: impl FnOnce(&std::path::Path) -> R) -> R {
    let _lock = crate::storage::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("routing-policy.json");
    if let Some(doc) = doc {
        std::fs::write(&path, doc.to_string()).unwrap();
    }
    let prev = (
        std::env::var_os("JCODE_ROUTING_POLICY"),
        std::env::var_os("JCODE_HOME"),
    );
    crate::env::set_var("JCODE_ROUTING_POLICY", &path);
    crate::env::set_var("JCODE_HOME", tmp.path());
    let out = f(tmp.path());
    for (key, value) in [("JCODE_ROUTING_POLICY", prev.0), ("JCODE_HOME", prev.1)] {
        match value {
            Some(v) => crate::env::set_var(key, v),
            None => crate::env::remove_var(key),
        }
    }
    out
}

/// 200k budget, a 95k static prefix, and `conversation_tokens` of conversation in 20 messages.
fn manager_with(conversation_tokens: usize, prefix: usize) -> (CompactionManager, Vec<Message>) {
    let mut manager = CompactionManager::new().with_budget(200_000);
    manager.set_mode(crate::config::CompactionMode::Reactive);
    manager.set_static_prefix_tokens(prefix);
    manager.set_transport(Some("websocket"));
    let per = conversation_tokens * jcode_compaction_core::CHARS_PER_TOKEN / 20;
    let messages: Vec<_> = (0..20).map(|_| msg(per)).collect();
    for m in &messages {
        manager.notify_message_added_with(m);
    }
    // Provider-observed input covers the static prefix too, as real usage reports do.
    manager.update_observed_input_tokens((conversation_tokens + prefix) as u64);
    (manager, messages)
}

fn ledger(home: &std::path::Path) -> String {
    std::fs::read_to_string(home.join("logs/hook-telemetry.jsonl")).unwrap_or_default()
}

#[test]
fn large_static_prefix_keeps_working_headroom_and_holds() {
    with_policy(Some(policy(8_000)), |_| {
        // 95k prefix + 60k conversation = 155k/200k = 77.5% total: the legacy 0.75 ratio would
        // compact. Working room 105k, 60k used = 57%: hold.
        let (manager, messages) = manager_with(60_000, 95_000);
        assert!(manager.context_usage_with(&messages) > 0.75);
        assert_eq!(
            manager.headroom_decision(&messages),
            Some(HeadroomDecision::Hold)
        );
        assert!(!manager.should_compact_with(&messages));
    });
}

#[test]
fn working_trigger_fires_once_conversation_fills_the_working_room() {
    with_policy(Some(policy(8_000)), |_| {
        // Working room 105k, 85k used = 81% >= 0.8 persistent trigger; total 180k = 90% would be
        // safety, so check the working branch with a smaller prefix: 60k prefix, 120k used of 140k.
        let (manager, messages) = manager_with(115_000, 60_000);
        assert_eq!(
            manager.headroom_decision(&messages),
            Some(HeadroomDecision::Working)
        );
        assert!(manager.should_compact_with(&messages));
    });
}

#[test]
fn stateless_transport_uses_its_own_trigger() {
    with_policy(Some(policy(8_000)), |_| {
        // 60k prefix, 100k used of 140k working room = 71%: >= 0.7 stateless, < 0.8 persistent.
        let (mut manager, messages) = manager_with(100_000, 60_000);
        assert_eq!(
            manager.headroom_decision(&messages),
            Some(HeadroomDecision::Hold)
        );
        manager.set_transport(Some("https"));
        assert_eq!(
            manager.headroom_decision(&messages),
            Some(HeadroomDecision::Working)
        );
    });
}

#[test]
fn low_yield_compaction_is_gated_by_the_reclaim_floor() {
    with_policy(Some(policy(200_000)), |_| {
        let (manager, messages) = manager_with(115_000, 60_000);
        assert_eq!(
            manager.headroom_decision(&messages),
            Some(HeadroomDecision::LowYield)
        );
        assert!(!manager.should_compact_with(&messages));
    });
}

#[test]
fn thrash_breaker_trips_writes_one_row_and_defers_to_the_safety_ceiling() {
    with_policy(Some(policy(8_000)), |home| {
        let (mut manager, messages) = manager_with(115_000, 60_000);
        manager.note_round();
        manager.record_headroom_compaction();
        manager.note_round();
        manager.record_headroom_compaction();
        manager.note_round();
        manager.record_headroom_compaction();
        assert_eq!(
            manager.headroom_decision(&messages),
            Some(HeadroomDecision::Thrashing)
        );
        assert!(!manager.should_compact_with(&messages));
        let rows = ledger(home);
        assert_eq!(rows.matches("\"thrash_breaker\"").count(), 1, "{rows}");
        // Past the window the breaker closes and the working trigger fires again.
        for _ in 0..12 {
            manager.note_round();
        }
        assert_eq!(
            manager.headroom_decision(&messages),
            Some(HeadroomDecision::Working)
        );
    });
}

#[test]
fn missing_policy_fails_closed_to_the_legacy_trigger_with_a_ledger_row() {
    with_policy(None, |home| {
        let (manager, messages) = manager_with(60_000, 95_000);
        assert_eq!(manager.headroom_decision(&messages), None);
        // Legacy ratio (77.5% >= 0.75 default reactive threshold) still compacts.
        assert_eq!(
            manager.should_compact_with(&messages),
            manager.context_usage_with(&messages) >= manager.reactive_threshold()
        );
        assert!(ledger(home).contains("\"policy_unavailable\""));
    });
}
