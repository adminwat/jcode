#[test]
fn picker_startup_contract_requires_explicit_effort_and_unique_parent_tier() {
    let mut raw: serde_json::Value = serde_json::from_str(POLICY).unwrap();
    raw["phases"] = serde_json::json!({
        "startup_phase": "planning", "effort": {"planning": "high"},
        "effort_order": ["low", "medium", "high"], "max_effort": "high"
    });
    let policy = Policy::from_json(&raw.to_string()).unwrap();
    let (tier, effort) = policy.picker_startup_contract().unwrap();
    assert_eq!(tier, "deep_architecture");
    assert_eq!(effort, "high");
    raw["phases"]["effort"]["planning"] = serde_json::json!("low");
    assert!(
        Policy::from_json(&raw.to_string())
            .unwrap()
            .picker_startup_contract()
            .is_err()
    );
    raw["phases"]["effort"]["planning"] = serde_json::json!("high");
    for effort in ["none", "minimal", "low", "medium"] {
        raw["phases"]["effort"]["planning"] = serde_json::json!(effort);
        raw["phases"]["max_effort"] = serde_json::json!(effort);
        raw["phases"]["effort_order"] = serde_json::json!([effort]);
        assert!(
            Policy::from_json(&raw.to_string())
                .unwrap()
                .picker_startup_contract()
                .is_err(),
            "startup must reject {effort} even when it is the policy maximum"
        );
    }
    raw["phases"]["effort"]["planning"] = serde_json::json!("high");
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
    assert!(policy.rank(PARENT_TIER, &legacy, &approved(), 0, &HashSet::new(), &|_| true).is_empty());
}
