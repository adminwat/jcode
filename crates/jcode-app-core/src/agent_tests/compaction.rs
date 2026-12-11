use super::*;

#[tokio::test]
async fn messages_for_provider_applies_manual_compaction_in_native_auto_mode() {
    let provider: Arc<dyn Provider> = Arc::new(NativeAutoCompactionProvider);
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);
    agent.session.startup_context = Some(crate::session::StoredStartupContext {
        session_id: agent.session.id.clone(),
        cwd: agent.session.working_dir.clone(),
        commands: crate::hooks::hook_commands("startup_context"),
        context: String::new(),
    });
    for i in 0..30 {
        agent.add_message(
            Role::User,
            vec![ContentBlock::Text {
                text: format!(
                    "Execution Mode: Direct Implementation\nturn {i} {}",
                    "x".repeat(120)
                ),
                cache_control: None,
            }],
        );
    }
    agent.provider_session_id = Some("stale-provider-session".to_string());
    agent.session.provider_session_id = Some("stale-provider-session".to_string());
    let provider_messages = agent.provider_messages();
    let (message, success) = agent.request_manual_compaction();
    assert!(success, "manual compaction should start: {message}");
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut event = None;
    let mut compacted_messages = Vec::new();
    while Instant::now() < deadline {
        let (messages, maybe_event) = agent.messages_for_provider();
        if maybe_event.is_some() {
            event = maybe_event;
            compacted_messages = messages;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let event = event.expect("manual compaction event should be applied");
    assert_eq!(event.trigger, "manual");
    assert!(agent.session.compaction.is_some());
    assert!(agent.provider_session_id.is_none());
    assert!(agent.session.provider_session_id.is_none());
    assert!(compacted_messages.len() < provider_messages.len());
    let ContentBlock::Text { text, .. } = &compacted_messages[0].content[0] else {
        panic!("expected active directive")
    };
    assert!(text.contains("Execution Mode: Direct Implementation") && text.contains("turn 29"));
    let content = serde_json::to_string(&compacted_messages[0].content).unwrap();
    assert!(
        content.contains("Previous Conversation Summary") && content.contains("manual summary")
    );
}
