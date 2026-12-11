use super::*;

#[test]
fn live_shaped_routes_without_metadata_resolve_every_tier() {
    // Live list_models rows: no cheapness, no advertised window.
    let p = Policy::from_json(POLICY).unwrap();
    let r = vec![
        route("m-oauth", "code-assist-oauth", "", None, 0),
        route("m-acct", "claude-oauth@acct", "account acct", None, 0),
        route(
            "m-loc",
            "openai-compatible:l",
            "http://localhost:11434/v1",
            None,
            0,
        ),
    ];
    for tier in ALL_TIERS {
        let ranked = p.rank(
            tier,
            &r,
            &HashSet::new(),
            (1_000, &[]),
            &HashSet::new(),
            &|_| true,
        );
        assert!(!ranked.is_empty(), "{tier} resolved nothing");
    }
    let cold = p.rank(
        SWARM_TIER,
        &r,
        &HashSet::new(),
        (0, &[]),
        &HashSet::new(),
        &|_| false,
    );
    assert_eq!(cold[0].1, Billing::Oauth);
}

#[test]
fn empty_stop_failover_prefers_different_provider() {
    let mut p = Policy::from_json(POLICY).unwrap();
    let mut r = vec![
        ctx_route("big", "x-oauth@a", "", 50),
        ctx_route("m-oauth-big", "x-oauth@b", "", 40),
        ctx_route("m-oauth-small", "x-oauth@c", "", 5),
    ];
    for (index, route) in r.iter_mut().enumerate() {
        let mut metadata = p
            .models
            .get(&(route.provider.clone(), route.model.clone()))
            .unwrap()
            .clone();
        route.provider = format!("test-provider-{index}");
        metadata.provider = route.provider.clone();
        p.models
            .insert((route.provider.clone(), route.model.clone()), metadata);
    }
    let choose = |policy: &Policy, routes: &[ModelRoute], excluded: &HashSet<String>| {
        empty_stop_failover_with_policy(
            policy,
            routes,
            &r[0].model,
            Some(&r[0].api_method),
            excluded,
        )
    };
    let selected = choose(&p, &r, &HashSet::new()).unwrap();
    assert_ne!(selected.provider, r[0].provider);
    let excluded = [route_id(&r[1]), route_id(&r[2])].into_iter().collect();
    assert!(choose(&p, &r, &excluded).is_none());
    p.models
        .remove(&(r[0].provider.clone(), r[0].model.clone()));
    assert!(choose(&p, &r, &HashSet::new()).is_none());
}

#[test]
fn capability_registry_rejects_missing_invalid_and_duplicate_metadata() {
    let source: serde_json::Value = serde_json::from_str(POLICY).unwrap();
    for field in [
        "approved",
        "deprecated",
        "provider",
        "model",
        "purpose",
        "capabilities",
        "task_profiles",
        "supported_effort_levels",
        "context_window",
    ] {
        let mut value = source.clone();
        value["models"][0].as_object_mut().unwrap().remove(field);
        assert!(
            Policy::from_json(&value.to_string()).is_none(),
            "missing {field}"
        );
    }
    for field in ["provider", "model", "purpose"] {
        let mut value = source.clone();
        value["models"][0][field] = serde_json::json!("");
        assert!(
            Policy::from_json(&value.to_string()).is_none(),
            "empty {field}"
        );
    }
    for field in ["capabilities", "task_profiles"] {
        let mut value = source.clone();
        value["models"][0][field] = serde_json::json!([]);
        assert!(
            Policy::from_json(&value.to_string()).is_none(),
            "empty {field}"
        );
    }
    for invalid in [
        serde_json::Value::Null,
        serde_json::json!("unknown"),
        serde_json::json!([""]),
    ] {
        let mut value = source.clone();
        value["models"][0]["supported_effort_levels"] = invalid;
        assert!(
            Policy::from_json(&value.to_string()).is_none(),
            "invalid supported_effort_levels"
        );
    }
    let mut value = source.clone();
    value["models"][0]["context_window"] = serde_json::json!(0);
    assert!(Policy::from_json(&value.to_string()).is_none());
    let mut value = source;
    let duplicate = value["models"][0].clone();
    value["models"].as_array_mut().unwrap().push(duplicate);
    assert!(Policy::from_json(&value.to_string()).is_none());
}

#[test]
fn registry_approval_and_deprecation_gate_every_candidate() {
    let source: serde_json::Value = serde_json::from_str(POLICY).unwrap();
    let metadata = &source["models"][0];
    let candidate = route(metadata["model"].as_str().unwrap(), "x-oauth", "", None, 0);
    let mut candidate = candidate;
    candidate.provider = metadata["provider"].as_str().unwrap().to_owned();
    for (approved, deprecated, eligible) in [
        (true, false, true),
        (false, false, false),
        (true, true, false),
        (false, true, false),
    ] {
        let mut value = source.clone();
        value["models"][0]["approved"] = serde_json::json!(approved);
        value["models"][0]["deprecated"] = serde_json::json!(deprecated);
        let policy = Policy::from_json(&value.to_string()).unwrap();
        assert_eq!(policy.registry_approved(&candidate), eligible);
        let routes = [candidate.clone()];
        let ranked = policy.rank(
            PARENT_TIER,
            &routes,
            &HashSet::new(),
            (0, &[]),
            &HashSet::new(),
            &|_| true,
        );
        assert_eq!(!ranked.is_empty(), eligible);
    }
}
