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
        agent.apply_startup_routing(crate::hooks::StartupRouting {
            model: Some(route.model), effort: effort.map(str::to_owned),
        }).unwrap();
        assert_eq!(agent.provider.model(), "policy-model");
        assert_eq!(agent.provider.reasoning_effort().as_deref(), effort);
    }
}
