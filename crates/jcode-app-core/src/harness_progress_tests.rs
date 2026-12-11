use super::*;

fn policy() -> CompactionPolicy {
    CompactionPolicy::from_policy(&serde_json::json!({"invariants": {"compaction": {
        "working_token_ceiling": 100000,
        "deep_reclaim_target_tokens": 50000,
        "working_trigger_ratio": {"persistent": 0.8, "stateless": 0.7},
        "safety_ceiling_ratio": 0.9,
        "min_reclaim_tokens": 8000,
        "thrash": {"window_rounds": 12, "max_compactions_per_window": 2},
        "progress_watchdog": {"max_nonprogress_rounds": 5, "max_nonprogress_wall_s": 3600,
                              "refuse": ["broad_discovery"]}
    }}}))
    .unwrap()
}

/// Point the policy at a temp file and the ledger at a temp home for the closure.
fn with_policy<R>(f: impl FnOnce(&std::path::Path) -> R) -> R {
    let _lock = jcode_base::storage::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("routing-policy.json");
    let doc = serde_json::json!({"invariants": {"compaction": {
        "working_token_ceiling": 100000,
        "deep_reclaim_target_tokens": 50000,
        "working_trigger_ratio": {"persistent": 0.8, "stateless": 0.7},
        "safety_ceiling_ratio": 0.9, "min_reclaim_tokens": 8000,
        "thrash": {"window_rounds": 12, "max_compactions_per_window": 2},
        "progress_watchdog": {"max_nonprogress_rounds": 5, "max_nonprogress_wall_s": 3600,
                              "refuse": ["broad_discovery"]}}}});
    std::fs::write(&path, doc.to_string()).unwrap();
    let prev = (
        std::env::var_os("JCODE_ROUTING_POLICY"),
        std::env::var_os("JCODE_HOME"),
    );
    jcode_base::env::set_var("JCODE_ROUTING_POLICY", &path);
    jcode_base::env::set_var("JCODE_HOME", tmp.path());
    let out = f(tmp.path());
    for (key, value) in [("JCODE_ROUTING_POLICY", prev.0), ("JCODE_HOME", prev.1)] {
        match value {
            Some(v) => jcode_base::env::set_var(key, v),
            None => jcode_base::env::remove_var(key),
        }
    }
    out
}

#[test]
fn stall_bound_is_rounds_or_wall_clock() {
    let p = policy();
    assert!(!stalled(4, Duration::from_secs(10), &p));
    assert!(stalled(5, Duration::from_secs(10), &p));
    assert!(stalled(0, Duration::from_secs(3600), &p));
}

#[test]
fn read_verify_livelock_is_refused_until_progress_lands() {
    with_policy(|home| {
        let s = "watchdog-livelock";
        reset(s);
        let t = Instant::now();
        for _ in 0..5 {
            assert!(admit(s, "read", t).is_ok());
            record(s, "read", true, t);
        }
        let refused = admit(s, "agentgrep", t).unwrap_err();
        assert!(
            refused.contains("Execute the next pending step"),
            "{refused}"
        );
        // Execution tools stay allowed: the way out is to act, not to look again.
        assert!(admit(s, "bash", t).is_ok());
        assert!(admit(s, "edit", t).is_ok());
        // A failed edit is not progress.
        record(s, "edit", false, t);
        assert!(admit(s, "read", t).is_err());
        record(s, "edit", true, t);
        assert!(admit(s, "read", t).is_ok());
        let rows = std::fs::read_to_string(home.join("logs/hook-telemetry.jsonl")).unwrap();
        assert_eq!(rows.matches("\"watchdog_tripped\"").count(), 1, "{rows}");
        assert_eq!(rows.matches("\"watchdog_cleared\"").count(), 1, "{rows}");
        reset(s);
    });
}

#[test]
fn missing_policy_never_refuses() {
    let _lock = jcode_base::storage::lock_test_env();
    let prev = std::env::var_os("JCODE_ROUTING_POLICY");
    jcode_base::env::set_var("JCODE_ROUTING_POLICY", "off");
    let s = "watchdog-no-policy";
    reset(s);
    let t = Instant::now();
    for _ in 0..500 {
        record(s, "read", true, t);
    }
    let admitted = admit(s, "read", t);
    match prev {
        Some(v) => jcode_base::env::set_var("JCODE_ROUTING_POLICY", v),
        None => jcode_base::env::remove_var("JCODE_ROUTING_POLICY"),
    }
    reset(s);
    assert!(admitted.is_ok());
}
