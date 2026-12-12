#[test]
fn test_local_failover_revalidates_runtime_source_pool_at_expiry() {
    for (initial_provider, source_key, exclude) in [
        ("claude", "anthropic-api", false),
        ("openai", "openai:openai-otter", true),
    ] {
        with_temp_jcode_home(|| {
            write_test_config(
                "[provider]\ncross_provider_failover = \"countdown\"\nexhausted_usage_immediate_failover = false\n",
            );
            let (mut app, active_provider) = create_switchable_test_app(initial_provider);
            // Deliberately stale metadata must not override runtime identity.
            app.session.route_api_method = Some("claude-oauth@stale-account".into());
            let prompt = crate::provider::ProviderFailoverPrompt {
                from_provider: "stale-provider".into(),
                from_label: "Previous account".into(),
                to_provider: "openai".into(),
                to_label: "OpenAI fox".into(),
                target_route: Some("openai-oauth@openai-fox:gpt-5.4".into()),
                reason: "OAuth usage exhausted".into(),
                estimated_input_chars: 400,
                estimated_input_tokens: 100,
            };
            app.handle_turn_error(failover_error_message(&prompt));
            assert!(app.pending_provider_failover.is_some());
            let mut pool = crate::auth::account_pool::AccountPool::load();
            pool.members.retain(|member| member != source_key);
            if exclude {
                pool.excluded.push(source_key.into());
            }
            pool.save().unwrap();
            app.pending_provider_failover.as_mut().unwrap().deadline =
                Instant::now() - Duration::from_secs(1);
            app.maybe_progress_provider_failover_countdown();
            assert_eq!(active_provider.lock().unwrap().as_str(), initial_provider);
            assert!(!app.pending_turn);
            assert!(app.pending_provider_failover.is_none());
            assert!(app.display_messages.iter().any(|message| {
                message
                    .content
                    .contains("Source is no longer in the auto-switch pool")
            }));
        });
    }
}
