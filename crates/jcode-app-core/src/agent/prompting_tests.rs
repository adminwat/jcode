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
