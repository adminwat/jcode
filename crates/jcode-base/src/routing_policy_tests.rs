use super::*;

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
