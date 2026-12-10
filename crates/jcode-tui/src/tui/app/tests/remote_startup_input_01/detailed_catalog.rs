#[test]
fn test_model_picker_remote_falls_back_to_current_model_when_catalog_empty() {
    // Temp home: an empty remote catalog triggers hydration of the persisted
    // remote catalog cache, so a shared test home would replace the fallback
    // entry with whatever routes another test cached.
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("openrouter".to_string());
        app.remote_provider_model = Some("anthropic/claude-sonnet-4".to_string());
        configure_test_remote_picker_policy(&mut app);
        app.remote_available_entries.clear();
        app.remote_model_options.clear();

        app.open_model_picker();

        let picker = app
            .inline_interactive_state
            .as_ref()
            .expect("model picker should open with current-model fallback");

        assert_eq!(picker.entries.len(), 1);
        assert_eq!(picker.entries[0].name, "anthropic/claude-sonnet-4");
        assert_eq!(picker.entries[0].options.len(), 1);
        assert_eq!(picker.entries[0].options[0].provider, "openrouter");
        assert_eq!(picker.entries[0].options[0].api_method, "current");
        assert!(picker.entries[0].options[0].available);
    });
}

/// A names-only catalog (what the server sends when the fully-routed frame is
/// oversized) leaves placeholder routes in place. The detailed catalog that
/// follows carries the same model names, so the no-op fast path must still
/// recognize it as a change and let the real routes land.
#[test]
fn test_detailed_catalog_replaces_placeholder_routes_after_names_only_update() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();

        app.is_remote = true;
        app.remote_provider_name = Some("Copilot".to_string());

        // Names-only frame: same model list, no route expansion.
        app.handle_server_event(
            crate::protocol::ServerEvent::AvailableModelsUpdated {
                picker_policy: Some(jcode_provider_core::ModelPickerPolicy {
                    effort: "high".into(),
                    ranked_routes: vec![],
                }),
                provider_name: Some("Copilot".to_string()),
                provider_model: Some("claude-opus-4.6".to_string()),
                available_models: vec!["claude-opus-4.6".to_string()],
                available_model_routes: Vec::new(),
            },
            &mut remote,
        );

        // Detailed frame with identical model names but real routes.
        let detailed_redraw = app.handle_server_event(
            crate::protocol::ServerEvent::AvailableModelsUpdated {
                picker_policy: Some(jcode_provider_core::ModelPickerPolicy {
                    effort: "high".into(),
                    ranked_routes: vec![],
                }),
                provider_name: Some("Copilot".to_string()),
                provider_model: Some("claude-opus-4.6".to_string()),
                available_models: vec!["claude-opus-4.6".to_string()],
                available_model_routes: vec![crate::provider::ModelRoute {
                    model: "claude-opus-4.6".to_string(),
                    provider: "Copilot".to_string(),
                    api_method: "copilot".to_string(),
                    available: true,
                    detail: String::new(),
                    usage: None,
                    cheapness: None,
                }],
            },
            &mut remote,
        );

        assert!(
            detailed_redraw,
            "detailed routes arriving after a names-only frame must repaint"
        );
        assert!(
            app.remote_model_options
                .iter()
                .any(|route| route.api_method == "copilot"),
            "detailed routes must replace the names-only placeholder state"
        );
    });
}
