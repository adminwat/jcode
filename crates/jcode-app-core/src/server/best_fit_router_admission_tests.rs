use super::*;

#[test]
fn registry_membership_gates_pinned_dispatch_and_catalogs() {
    with_tmp_state(|| {
        let home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        home.write_env_file("anthropic.env", "ANTHROPIC_API_KEY", "fixture-only-catalog")
            .unwrap();
        let mut raw: Value = serde_json::from_str(POLICY).unwrap();
        raw["phases"]["startup_phase"] = serde_json::json!("planning");
        raw["phases"]["startup_effort_normalization"] =
            serde_json::json!({"require_registry_approved": true});
        raw["phases"]["local_preferences"] = serde_json::json!({
            "unapproved_primary": "registry_primary", "unapproved_background": "clear",
            "telemetry_event": "model_preferences_reconciled"
        });
        let mut candidates = routes();
        candidates[2].api_method = "anthropic-api".into();
        let selected = candidates[2].clone();
        let mut unknown = selected.clone();
        unknown.model = format!("{}-{}", selected.model, std::process::id());
        candidates.push(unknown.clone());
        let policy = Policy::from_json(&raw.to_string()).unwrap();
        assert!(policy.registry_approved(&selected));
        assert!(!policy.registry_approved(&unknown));
        set_manual_pin("registry-pin", &unknown.model, &route_id(&unknown));
        let picked = dispatch(
            &policy,
            "registry-pin",
            "design architecture",
            &candidates,
            &|_| true,
            std::process::id(),
        )
        .unwrap();
        assert_ne!(picked.route.model, unknown.model);
        set_manual_pin("registry-pin", &selected.model, &route_id(&selected));
        assert!(policy.trip(&route_id(&selected), "429"));
        for prompt in ["design architecture", "implement parser"] {
            let picked = dispatch(
                &policy,
                "registry-pin",
                prompt,
                &candidates,
                &|_| true,
                std::process::id(),
            )
            .unwrap();
            assert_eq!(picked.route.model, selected.model);
        }
        clear_manual_pin("registry-pin");
        assert!(manual_pin("registry-pin").is_none());
        let picked = dispatch(
            &policy,
            "registry-pin",
            "design architecture",
            &candidates,
            &|_| true,
            std::process::id(),
        )
        .unwrap();
        assert_ne!(picked.route.model, selected.model);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("policy.json");
        raw["invariants"]["dynamic_model_registry"]["require_authenticated"] = Value::Bool(true);
        std::fs::write(&path, raw.to_string()).unwrap();
        let previous = std::env::var_os("JCODE_ROUTING_POLICY");
        jcode_base::env::set_var("JCODE_ROUTING_POLICY", &path);
        let mut snapshot = jcode_provider_core::ModelCatalogSnapshot::new(
            None,
            None,
            candidates.iter().map(|route| route.model.clone()).collect(),
            candidates,
        );
        crate::server::model_refresh::gate_catalog(&mut snapshot);
        let admitted = snapshot.clone();
        jcode_base::env::set_var("JCODE_ROUTING_POLICY", "off");
        crate::server::model_refresh::gate_catalog(&mut snapshot);
        match previous {
            Some(value) => jcode_base::env::set_var("JCODE_ROUTING_POLICY", value),
            None => jcode_base::env::remove_var("JCODE_ROUTING_POLICY"),
        }
        assert!(!admitted.model_routes.is_empty());
        assert!(
            admitted
                .model_routes
                .iter()
                .all(|route| policy.registry_approved(route))
        );
        assert!(!admitted.available_models.contains(&unknown.model));
        assert!(snapshot.model_routes.is_empty() && snapshot.available_models.is_empty());
    });
}
