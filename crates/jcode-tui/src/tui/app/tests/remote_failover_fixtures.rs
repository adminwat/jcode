fn with_remote_failover_policy<T>(f: impl FnOnce() -> T) -> T {
    with_temp_jcode_home(|| {
        let path = std::path::PathBuf::from(std::env::var_os("JCODE_HOME").unwrap())
            .join("routing-policy.json");
        let _policy = EnvRestoreGuard::set("JCODE_ROUTING_POLICY", &path);
        let mut policy: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../jcode-app-core/src/server/best_fit_router_fixture.json"
        ))
        .unwrap();
        policy["phases"]["startup_effort_normalization"] =
            serde_json::json!({"require_registry_approved": true});
        policy["phases"]["startup_phase"] = serde_json::json!("planning");
        policy["phases"]["local_preferences"] = serde_json::json!({
            "unapproved_primary": "registry_primary", "unapproved_background": "clear",
            "telemetry_event": "model_preferences_reconciled"
        });
        let models = policy["models"].as_array_mut().unwrap();
        for (provider, model) in [
            ("OpenAI", "gpt-5.4"),
            ("OpenAI", "gpt-5.5"),
            ("Copilot", "claude-opus-4.6"),
            ("Anthropic", "claude-sonnet-4"),
            ("Anthropic", "claude-opus-4"),
        ] {
            models.push(serde_json::json!({
                "provider": provider, "model": model, "approved": true, "deprecated": false,
                "purpose": "test", "capabilities": ["tools"], "task_profiles": ["general"],
                "supported_effort_levels": ["low", "medium", "high"], "context_window": 200000
            }));
        }
        std::fs::write(&path, policy.to_string()).unwrap();
        f()
    })
}

fn remote_exact_failover_fixture() -> (App, crate::tui::backend::RemoteConnection) {
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_name = Some("Anthropic".into());
    app.remote_provider_model = Some("claude-sonnet-4".into());
    app.session.route_api_method = Some("claude-oauth@claude-otter".into());
    app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::Oauth);
    let mut target = openai_oauth_route("gpt-5.4");
    target.api_method = "openai-oauth@openai-fox".into();
    app.remote_model_options = vec![target];
    app.rate_limit_pending_message = Some(PendingRemoteMessage {
        content: "hi".into(),
        images: vec![],
        is_system: false,
        system_reminder: None,
        auto_retry: false,
        retry_attempts: 0,
        retry_at: None,
    });
    app.last_submitted_input = Some("hi".into());
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    let prompt = jcode_provider_core::ProviderFailoverPrompt {
        from_provider: "claude".into(),
        from_label: "Anthropic".into(),
        to_provider: "openai".into(),
        to_label: "OpenAI fox".into(),
        target_route: Some("openai-oauth@openai-fox:gpt-5.4".into()),
        reason: "OAuth usage exhausted".into(),
        estimated_input_chars: 400,
        estimated_input_tokens: 100,
    };
    app.handle_server_event(
        crate::protocol::ServerEvent::Error {
            id: 21,
            message: prompt.to_error_message(),
            retry_after_secs: None,
        },
        &mut remote,
    );
    (app, remote)
}
