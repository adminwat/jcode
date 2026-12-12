#[test]
fn picker_shared_loader_rejects_missing_admission_metadata() {
    let _guard = jcode_base::storage::lock_test_env();
    let previous = std::env::var_os("JCODE_ROUTING_POLICY");
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("policy.json");
    let mut raw: Value = serde_json::from_str(POLICY).unwrap();
    raw["invariants"]["dynamic_model_registry"]["require_authenticated"] = Value::Bool(true);
    raw["phases"]["startup_phase"] = serde_json::json!("planning");
    raw["phases"]["startup_effort_normalization"] =
        serde_json::json!({"require_registry_approved": true});
    raw["phases"]["local_preferences"] = serde_json::json!({
        "unapproved_primary": "registry_primary", "unapproved_background": "clear",
        "telemetry_event": "model_preferences_reconciled"
    });
    jcode_base::env::set_var("JCODE_ROUTING_POLICY", &path);
    std::fs::write(&path, raw.to_string()).unwrap();
    let valid = Policy::load().is_some();
    let mut rejected = Vec::new();
    for key in ["startup_phase", "startup_effort_normalization", "local_preferences"] {
        let mut invalid = raw.clone();
        invalid["phases"].as_object_mut().unwrap().remove(key);
        std::fs::write(&path, invalid.to_string()).unwrap();
        rejected.push((key, Policy::load().is_none()));
    }
    for approval in [Value::Null, serde_json::json!(false)] {
        let mut invalid = raw.clone();
        invalid["invariants"]["dynamic_model_registry"]["require_registry_approved"] = approval;
        std::fs::write(&path, invalid.to_string()).unwrap();
        rejected.push(("require_registry_approved", Policy::load().is_none()));
    }
    match previous {
        Some(value) => jcode_base::env::set_var("JCODE_ROUTING_POLICY", value),
        None => jcode_base::env::remove_var("JCODE_ROUTING_POLICY"),
    }
    assert!(valid, "canonical policy must load");
    for (key, rejected) in rejected {
        assert!(rejected, "shared consumers accepted missing {key}");
    }
}

#[test]
fn picker_startup_contract_requires_explicit_effort_and_unique_parent_tier() {
    let mut raw: serde_json::Value = serde_json::from_str(POLICY).unwrap();
    raw["phases"] = serde_json::json!({
        "startup_phase": "planning", "classify": {"planning": {"effort": "high"}},
        "effort_order": ["low", "medium", "high"], "max_effort": "high"
    });
    let policy = Policy::from_json(&raw.to_string()).unwrap();
    let (tier, effort) = policy.picker_startup_contract().unwrap();
    assert_eq!(tier, "deep_architecture");
    assert_eq!(effort, "high");
    raw["phases"]["classify"]["planning"]["effort"] = serde_json::json!("low");
    assert_eq!(Policy::from_json(&raw.to_string()).unwrap()
        .picker_startup_contract().unwrap().1, "low");
    raw["phases"]["classify"]["planning"]["effort"] = serde_json::json!("high");
    for effort in ["none", "minimal", "low", "medium"] {
        raw["phases"]["classify"]["planning"]["effort"] = serde_json::json!(effort);
        raw["phases"]["max_effort"] = serde_json::json!(effort);
        raw["phases"]["effort_order"] = serde_json::json!([effort]);
        assert_eq!(
            Policy::from_json(&raw.to_string())
                .unwrap()
                .picker_startup_contract()
                .unwrap().1,
            effort,
            "startup must honor the policy effort without a separate literal floor"
        );
    }
    raw["phases"]["classify"]["planning"]["effort"] = serde_json::json!("high");
    raw["phases"]["max_effort"] = serde_json::json!("high");
    raw["phases"]["effort_order"] = serde_json::json!(["low", "medium", "high"]);
    raw["tiers"]["duplicate"] = raw["tiers"]["deep_architecture"].clone();
    assert!(
        Policy::from_json(&raw.to_string())
            .unwrap()
            .picker_startup_contract()
            .is_err()
    );
    raw["tiers"].as_object_mut().unwrap().remove("duplicate");
    raw["phases"]
        .as_object_mut()
        .unwrap()
        .remove("startup_phase");
    assert!(
        Policy::from_json(&raw.to_string())
            .unwrap()
            .picker_startup_contract()
            .is_err()
    );
}

#[test]
fn picker_and_startup_share_phase_ceiling_and_fail_closed_validation() {
    let mut raw: serde_json::Value = serde_json::from_str(POLICY).unwrap();
    raw["phases"] = serde_json::json!({
        "startup_phase": "planning", "classify": {"planning": {"effort": "larger"}},
        "effort_order": ["bounded", "larger"], "max_effort": "bounded"
    });
    let phase = raw["phases"]["startup_phase"].as_str().unwrap().to_owned();
    let policy = Policy::from_json(&raw.to_string()).unwrap();
    assert_eq!(policy.phase_effort(&phase).as_deref(), Some("bounded"));
    assert_eq!(policy.picker_startup_contract().unwrap().1, "bounded");
    for invalid in [serde_json::Value::Null, serde_json::json!("unknown")] {
        raw["phases"]["max_effort"] = invalid;
        let policy = Policy::from_json(&raw.to_string()).unwrap();
        assert!(policy.phase_effort(&phase).is_none());
        assert!(policy.picker_startup_contract().is_err());
    }
}

#[test]
fn picker_refresh_ttl_comes_from_the_policy_or_is_absent() {
    let p = Policy::from_json(POLICY).unwrap();
    // The checked-in fixture carries the bound; a policy without it bounds nothing (no invented cadence).
    let bound = p.picker_refresh_ttl();
    let mut raw: serde_json::Value = serde_json::from_str(POLICY).unwrap();
    raw["invariants"]["catalog"]["picker_refresh_ttl_s"] = serde_json::json!(90);
    let with = Policy::from_json(&raw.to_string()).unwrap();
    assert_eq!(
        with.picker_refresh_ttl(),
        Some(std::time::Duration::from_secs(90))
    );
    raw["invariants"]["catalog"]["picker_refresh_ttl_s"] = serde_json::json!(0);
    assert_eq!(
        Policy::from_json(&raw.to_string())
            .unwrap()
            .picker_refresh_ttl(),
        None,
        "zero is not a cadence"
    );
    raw["invariants"]["catalog"]
        .as_object_mut()
        .unwrap()
        .remove("picker_refresh_ttl_s");
    assert_eq!(
        Policy::from_json(&raw.to_string())
            .unwrap()
            .picker_refresh_ttl(),
        None
    );
    let _ = bound;
}
#[test]
fn automatic_rank_excludes_legacy_registry_candidates() {
    let mut raw: serde_json::Value = serde_json::from_str(POLICY).unwrap();
    raw["phases"]["startup_effort_normalization"] = serde_json::json!({
        "require_registry_approved": true
    });
    let policy = Policy::from_json(&raw.to_string()).unwrap();
    let legacy = vec![route("retired-catalog-entry", "gemini", "", Some(RouteBillingKind::Subscription), 0)];
    assert!(policy.rank(PARENT_TIER, &legacy, &approved(), (0, &[]), &HashSet::new(), &|_| true).is_empty());
}
