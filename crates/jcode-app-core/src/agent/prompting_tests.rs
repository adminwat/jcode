#[tokio::test]
async fn startup_routing_absent_preserves_existing_selection() {
    let provider = Arc::new(LadderProvider::new(vec!["low", "high"], Some("high")));
    let mut agent = agent_with(provider).await;
    agent.startup_context_source = "create".into();
    let generation = agent.provider_model_selection_generation();
    agent
        .apply_startup_routing(crate::hooks::StartupRouting::default())
        .unwrap();
    assert_eq!(agent.provider.model(), "ladder-model");
    assert_eq!(agent.provider.reasoning_effort().as_deref(), Some("high"));
    assert_eq!(agent.provider_model_selection_generation(), generation);
}
#[tokio::test]
async fn startup_routing_uses_none_only_and_empty_target_capabilities() {
    for (ladder, effort) in [(vec!["none"], Some("none")), (vec![], None)] {
        let mut provider = LadderProvider::new(vec!["high"], None);
        provider.target_ladder = Some(ladder.clone());
        let provider = Arc::new(provider);
        let route = provider.model_routes().into_iter()
            .find(|route| route.model == "policy-model").unwrap();
        assert_eq!(route.supported_effort_levels(provider.as_ref()).unwrap(), ladder);
        assert_eq!(provider.model(), "ladder-model", "probing mutated the live provider");
        let unavailable = provider.model_routes().into_iter()
            .find(|route| !route.available).unwrap();
        assert!(unavailable.with_effort_capabilities(provider.as_ref()).unwrap()
            ["supported_effort_levels"].is_null());
        let mut agent = agent_with(provider).await;
        agent.startup_context_source = "create".into();
        let _guard = jcode_base::storage::lock_test_env();
        let previous = std::env::var_os("JCODE_ROUTING_POLICY");
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("policy.json");
        let mut raw: serde_json::Value = serde_json::from_str(include_str!("../server/best_fit_router_fixture.json")).unwrap();
        let mut metadata = raw["models"][0].clone();
        metadata["provider"] = serde_json::json!(route.provider);
        metadata["model"] = serde_json::json!(route.model);
        raw["models"] = serde_json::json!([metadata]);
        raw["phases"]["startup_phase"] = serde_json::json!("planning");
        raw["phases"]["startup_effort_normalization"] = serde_json::json!({"require_registry_approved": true});
        raw["phases"]["local_preferences"] = serde_json::json!({
            "unapproved_primary": "registry_primary", "unapproved_background": "clear",
            "telemetry_event": "model_preferences_reconciled"
        });
        std::fs::write(&path, raw.to_string()).unwrap();
        jcode_base::env::set_var("JCODE_ROUTING_POLICY", &path);
        let result = agent.apply_startup_routing(crate::hooks::StartupRouting {
            model: Some(route.model), effort: effort.map(str::to_owned),
        });
        match previous {
            Some(value) => jcode_base::env::set_var("JCODE_ROUTING_POLICY", value),
            None => jcode_base::env::remove_var("JCODE_ROUTING_POLICY"),
        }
        result.unwrap();
        assert_eq!(agent.provider.model(), "policy-model");
        assert_eq!(agent.provider.reasoning_effort().as_deref(), effort);
    }
}

#[tokio::test]
async fn startup_routing_rejects_catalog_route_without_registry() {
    let provider = Arc::new(LadderProvider::new(vec!["high"], Some("high")));
    let candidate = provider.model_routes().into_iter().find(|route| route.available).unwrap();
    let mut agent = agent_with(provider).await;
    agent.startup_context_source = "create".into();
    let before = agent.provider_model_selection_generation();
    let _guard = jcode_base::storage::lock_test_env();
    let previous = std::env::var_os("JCODE_ROUTING_POLICY");
    jcode_base::env::set_var("JCODE_ROUTING_POLICY", "off");
    let result = agent.apply_startup_routing(crate::hooks::StartupRouting {
        model: Some(candidate.model), effort: Some("high".into()),
    });
    match previous {
        Some(value) => jcode_base::env::set_var("JCODE_ROUTING_POLICY", value),
        None => jcode_base::env::remove_var("JCODE_ROUTING_POLICY"),
    }
    assert!(result.unwrap_err().to_string().contains("routing policy"));
    assert_eq!(agent.provider_model_selection_generation(), before);
}
