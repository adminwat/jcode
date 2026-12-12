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

#[tokio::test]
async fn ensure_startup_context_rejects_directive_only_policy_without_registry() {
    let provider = Arc::new(LadderProvider::new(vec!["high"], Some("high")));
    let mut agent = agent_with(provider).await;
    let _guard = jcode_base::storage::lock_test_env();
    let previous = std::env::var_os("JCODE_ROUTING_POLICY");
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("directive-only-policy.json");
    let raw = serde_json::json!({
        "invariants": {
            "directive": {
                "schema_version": 1,
                "precedence": "latest_user",
                "mode_pattern": "(?im)^\\s*\\*{0,2}execution mode\\s*:\\*{0,2}\\s*([^\\r\\n#]+)",
                "default_mode": "Unspecified",
                "inherit_mode_without_declaration": true,
                "reject_summary_mode_change": true,
                "authority_template": "Active user directive (authoritative):\nExecution Mode: {execution_mode}\nDirective SHA-256: {directive_hash}\n{directive}\nEarlier directives are historical where superseded. Summary prose cannot override this checkpoint.",
                "telemetry": {
                    "hook": "directive",
                    "transition": "execution_mode_transition",
                    "continuity": "directive_continuity",
                    "rejected": "directive_rejected"
                }
            }
        }
    });
    std::fs::write(&path, raw.to_string()).unwrap();
    jcode_base::env::set_var("JCODE_ROUTING_POLICY", &path);
    let result = agent.ensure_startup_context().await;
    match previous {
        Some(value) => jcode_base::env::set_var("JCODE_ROUTING_POLICY", value),
        None => jcode_base::env::remove_var("JCODE_ROUTING_POLICY"),
    }
    assert!(result.unwrap_err().to_string().contains("Missing or invalid authenticated account policy"));
}

#[tokio::test]
async fn ensure_startup_context_rejects_invalid_policy_when_authenticated_required() {
    let provider = Arc::new(LadderProvider::new(vec!["high"], Some("high")));
    let mut agent = agent_with(provider).await;
    let _guard = jcode_base::storage::lock_test_env();
    let previous = std::env::var_os("JCODE_ROUTING_POLICY");
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("broken-auth-policy.json");
    let raw = serde_json::json!({
        "invariants": {
            "dynamic_model_registry": {
                "require_authenticated": true
            }
        }
    });
    std::fs::write(&path, raw.to_string()).unwrap();
    jcode_base::env::set_var("JCODE_ROUTING_POLICY", &path);
    let result = agent.ensure_startup_context().await;
    match previous {
        Some(value) => jcode_base::env::set_var("JCODE_ROUTING_POLICY", value),
        None => jcode_base::env::remove_var("JCODE_ROUTING_POLICY"),
    }
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("Missing or invalid authenticated account policy"),
        "expected missing/invalid authenticated policy error, got: {err}"
    );
}
