use super::*;

#[test]
fn empty_stop_budget_is_registry_owned_and_strict() {
    for retries in [0, 1, 7, u32::MAX] {
        let value =
            serde_json::json!({"invariants":{"empty_stop":{"max_empty_stop_retries":retries}}});
        assert_eq!(
            EmptyStopPolicy::from_policy(&value)
                .unwrap()
                .max_empty_stop_retries,
            retries
        );
    }
    for invalid in [
        Value::Null,
        serde_json::json!(-1),
        serde_json::json!(1.5),
        serde_json::json!("2"),
        serde_json::json!(u64::from(u32::MAX) + 1),
    ] {
        let value =
            serde_json::json!({"invariants":{"empty_stop":{"max_empty_stop_retries":invalid}}});
        assert!(EmptyStopPolicy::from_policy(&value).is_err(), "{value}");
    }
    assert!(EmptyStopPolicy::from_policy(&serde_json::json!({})).is_err());
}

#[test]
fn canonical_policy_is_independent_of_working_directory() {
    let _lock = crate::storage::lock_test_env();
    let temporary = tempfile::tempdir().unwrap();
    let canonical = temporary.path().join("global");
    let local = temporary.path().join("checkout");
    let home = temporary.path().join("home");
    for directory in [&canonical, &local, &home] {
        std::fs::create_dir_all(directory).unwrap();
    }
    let expected = canonical.join("routing-policy.json");
    std::fs::write(&expected, "{}").unwrap();
    std::fs::write(local.join("routing-policy.json"), "{}").unwrap();
    std::fs::write(home.join("routing-policy.json"), "{}").unwrap();
    let previous_directory = std::env::current_dir().unwrap();
    let previous: Vec<_> = [
        "JCODE_ROUTING_POLICY",
        "JCODE_HOME",
        "JCODE_CONTROL_PLANE_DIRS",
    ]
    .into_iter()
    .map(|key| (key, std::env::var_os(key)))
    .collect();
    crate::env::remove_var("JCODE_ROUTING_POLICY");
    crate::env::set_var("JCODE_HOME", &home);
    crate::env::set_var("JCODE_CONTROL_PLANE_DIRS", &canonical);
    let mut results: Vec<_> = [&local, &home]
        .into_iter()
        .map(|directory| {
            std::env::set_current_dir(directory).unwrap();
            policy_path()
        })
        .collect();
    let actual_home = dirs::home_dir().unwrap();
    crate::env::set_var("JCODE_ROUTING_POLICY", "relative-policy.json");
    for directory in [&local, &home] {
        std::env::set_current_dir(directory).unwrap();
        results.push(policy_path());
    }
    let telemetry = std::fs::read_to_string(home.join("logs/hook-telemetry.jsonl"));
    std::env::set_current_dir(previous_directory).unwrap();
    for (key, value) in previous {
        match value {
            Some(value) => crate::env::set_var(key, value),
            None => crate::env::remove_var(key),
        }
    }
    assert_eq!(
        results,
        vec![
            Some(expected.clone()),
            Some(expected.clone()),
            Some(actual_home.join("relative-policy.json")),
            Some(actual_home.join("relative-policy.json"))
        ]
    );
    let events: Vec<Value> = telemetry
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        events
            .iter()
            .any(|event| event["event"] == "canonical_precedence_resolved"
                && event["action"] == "canonical_invariant_wins"
                && event["canonical_policy"] == expected.to_string_lossy().as_ref()
                && event["ignored_cwd_policy"]
                    == local
                        .join("routing-policy.json")
                        .canonicalize()
                        .unwrap()
                        .to_string_lossy()
                        .as_ref()),
        "{events:?}"
    );
}

fn block() -> Value {
    serde_json::json!({"invariants": {"transport": {
        "cooldown_base_s": 30, "cooldown_max_s": 600, "jitter_fraction": 0.2,
        "context_ceiling_tokens": {"persistent": 120000, "stateless": 120000}
    }}})
}

#[test]
fn parses_the_complete_block() {
    let p = TransportPolicy::from_policy(&block()).unwrap();
    assert_eq!(p.cooldown_base, Duration::from_secs(30));
    assert_eq!(p.cooldown_max, Duration::from_secs(600));
    assert_eq!(p.ceiling("persistent"), Some(120000));
    assert_eq!(p.ceiling("stateless"), Some(120000));
}

type Mutation = (&'static str, fn(&mut Value));

#[test]
fn every_missing_or_invalid_key_fails_closed() {
    let cases: [Mutation; 8] = [
        ("block", |v| {
            v["invariants"].as_object_mut().unwrap().remove("transport");
        }),
        ("base", |v| {
            v["invariants"]["transport"]["cooldown_base_s"] = 0.into();
        }),
        ("max", |v| {
            v["invariants"]["transport"]["cooldown_max_s"] = Value::Null;
        }),
        ("max<base", |v| {
            v["invariants"]["transport"]["cooldown_max_s"] = 10.into();
        }),
        ("jitter", |v| {
            v["invariants"]["transport"]["jitter_fraction"] = 1.5.into();
        }),
        ("ceilings", |v| {
            v["invariants"]["transport"]
                .as_object_mut()
                .unwrap()
                .remove("context_ceiling_tokens");
        }),
        ("stateless", |v| {
            v["invariants"]["transport"]["context_ceiling_tokens"]
                .as_object_mut()
                .unwrap()
                .remove("stateless");
        }),
        ("tiny", |v| {
            v["invariants"]["transport"]["context_ceiling_tokens"]["persistent"] = 5.into();
        }),
    ];
    for (name, mutate) in cases {
        let mut v = block();
        mutate(&mut v);
        assert!(
            TransportPolicy::from_policy(&v).is_err(),
            "{name} must fail closed"
        );
    }
}

#[test]
fn cooldown_doubles_caps_and_jitter_only_shortens() {
    let p = TransportPolicy::from_policy(&block()).unwrap();
    assert_eq!(p.cooldown_for_streak(1, 0.0), Duration::from_secs(30));
    assert_eq!(p.cooldown_for_streak(2, 0.0), Duration::from_secs(60));
    assert_eq!(p.cooldown_for_streak(32, 0.0), Duration::from_secs(600));
    // Full jitter removes exactly jitter_fraction, never more, never lengthens.
    assert_eq!(p.cooldown_for_streak(1, 1.0), Duration::from_secs(24));
    for i in 0..=10 {
        let d = p.cooldown_for_streak(3, i as f64 / 10.0);
        assert!(
            d <= Duration::from_secs(120) && d >= Duration::from_secs(96),
            "{d:?}"
        );
    }
}

#[test]
fn telemetry_follows_jcode_home() {
    let _lock = crate::storage::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    let prev = std::env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", tmp.path());
    telemetry("transport", serde_json::json!({"event": "promoted"}));
    match prev {
        Some(v) => crate::env::set_var("JCODE_HOME", v),
        None => crate::env::remove_var("JCODE_HOME"),
    }
    let rows = std::fs::read_to_string(tmp.path().join("logs/hook-telemetry.jsonl")).unwrap();
    let row: Value = serde_json::from_str(rows.trim()).unwrap();
    assert_eq!(row["hook"], "transport");
    assert_eq!(row["event"], "promoted");
}

#[test]
fn unreadable_policy_dir_fails_closed_instead_of_panicking() {
    // A directory named like the policy is not a readable policy: discovery skips it and
    // load_raw never invents a document.
    let _lock = crate::storage::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    let prev = std::env::var_os("JCODE_ROUTING_POLICY");
    crate::env::set_var("JCODE_ROUTING_POLICY", tmp.path());
    let loaded = load_raw();
    match prev {
        Some(v) => crate::env::set_var("JCODE_ROUTING_POLICY", v),
        None => crate::env::remove_var("JCODE_ROUTING_POLICY"),
    }
    assert!(loaded.is_none());
}

fn compaction_block() -> Value {
    serde_json::json!({"invariants": {"compaction": {
        "working_trigger_ratio": {"persistent": 0.8, "stateless": 0.7},
            "safety_ceiling_ratio": 0.9,
            "working_token_ceiling": 140000,
            "deep_reclaim_target_tokens": 18000,
        "min_reclaim_tokens": 8000,
        "thrash": {"window_rounds": 12, "max_compactions_per_window": 2},
        "progress_watchdog": {"max_nonprogress_rounds": 60, "max_nonprogress_wall_s": 3600,
                              "refuse": ["broad_discovery"]}
    }}})
}

#[test]
fn compaction_policy_parses_the_complete_block() {
    let p = CompactionPolicy::from_policy(&compaction_block()).unwrap();
    assert_eq!(p.working_trigger("persistent"), Some(0.8));
    assert_eq!(p.working_trigger("stateless"), Some(0.7));
    assert_eq!(p.working_token_ceiling, 140000);
    assert_eq!(p.deep_reclaim_target_tokens, 18000);
    assert_eq!(p.min_reclaim_tokens, 8000);
    assert_eq!(p.max_nonprogress_wall, Duration::from_secs(3600));
    assert_eq!(p.watchdog_refuse, vec!["broad_discovery".to_string()]);
}

#[test]
fn every_missing_or_invalid_compaction_key_fails_closed() {
    let cases: [Mutation; 12] = [
        ("working ceiling missing", |v| {
            v["invariants"]["compaction"]
                .as_object_mut()
                .unwrap()
                .remove("working_token_ceiling");
        }),
        ("working ceiling zero", |v| {
            v["invariants"]["compaction"]["working_token_ceiling"] = 0.into();
        }),
        ("deep target missing", |v| {
            v["invariants"]["compaction"]
                .as_object_mut()
                .unwrap()
                .remove("deep_reclaim_target_tokens");
        }),
        ("deep target at ceiling", |v| {
            v["invariants"]["compaction"]["deep_reclaim_target_tokens"] = 140000.into();
        }),
        ("block", |v| {
            v["invariants"]
                .as_object_mut()
                .unwrap()
                .remove("compaction");
        }),
        ("stateless trigger", |v| {
            v["invariants"]["compaction"]["working_trigger_ratio"]
                .as_object_mut()
                .unwrap()
                .remove("stateless");
        }),
        ("ceiling below trigger", |v| {
            v["invariants"]["compaction"]["safety_ceiling_ratio"] = 0.5.into();
        }),
        ("reclaim zero", |v| {
            v["invariants"]["compaction"]["min_reclaim_tokens"] = 0.into();
        }),
        ("window <= max", |v| {
            v["invariants"]["compaction"]["thrash"]["window_rounds"] = 2.into();
        }),
        ("rounds missing", |v| {
            v["invariants"]["compaction"]["progress_watchdog"]
                .as_object_mut()
                .unwrap()
                .remove("max_nonprogress_rounds");
        }),
        ("wall zero", |v| {
            v["invariants"]["compaction"]["progress_watchdog"]["max_nonprogress_wall_s"] = 0.into();
        }),
        ("refuse empty", |v| {
            v["invariants"]["compaction"]["progress_watchdog"]["refuse"] = serde_json::json!([]);
        }),
    ];
    for (name, mutate) in cases {
        let mut v = compaction_block();
        mutate(&mut v);
        assert!(
            CompactionPolicy::from_policy(&v).is_err(),
            "{name} must fail closed"
        );
    }
}
