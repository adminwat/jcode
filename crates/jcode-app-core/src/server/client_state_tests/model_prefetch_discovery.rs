use super::*;

#[derive(Clone)]
struct StaticDiscoveryProvider(Arc<std::sync::atomic::AtomicBool>);

#[async_trait]
impl Provider for StaticDiscoveryProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::bail!("not used")
    }
    fn name(&self) -> &str {
        "static-discovery-regression"
    }
    fn model(&self) -> String {
        "static-fallback".into()
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
    fn available_models_display(&self) -> Vec<String> {
        let mut models = vec![self.model()];
        if self.0.load(std::sync::atomic::Ordering::SeqCst) {
            models.push("newly-published-model".into());
        }
        models
    }
    fn model_routes(&self) -> Vec<crate::provider::ModelRoute> {
        self.available_models_display()
            .into_iter()
            .map(|model| crate::provider::ModelRoute {
                model,
                provider: self.name().into(),
                api_method: "test".into(),
                available: true,
                detail: String::new(),
                cheapness: None,
                usage: None,
            })
            .collect()
    }
    async fn prefetch_models(&self) -> Result<()> {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn model_prefetch_discovers_new_models_despite_static_fallback_names() {
    let _guard = crate::storage::lock_test_env();
    struct RestorePolicy(Option<std::ffi::OsString>);
    impl Drop for RestorePolicy {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => crate::env::set_var("JCODE_ROUTING_POLICY", value),
                None => crate::env::remove_var("JCODE_ROUTING_POLICY"),
            }
        }
    }
    let _restore = RestorePolicy(std::env::var_os("JCODE_ROUTING_POLICY"));
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("policy.json");
    let mut policy: serde_json::Value =
        serde_json::from_str(include_str!("../best_fit_router_fixture.json")).unwrap();
    policy["models"] = serde_json::json!(["static-fallback", "newly-published-model"].map(
        |model| serde_json::json!({
            "approved": true, "deprecated": false,
            "provider": "static-discovery-regression", "model": model,
            "purpose": "test discovery", "capabilities": ["tools"],
            "task_profiles": ["general"], "supported_effort_levels": [],
            "context_window": 200000
        })
    ));
    policy["phases"]["startup_phase"] = serde_json::json!("planning");
    policy["phases"]["startup_effort_normalization"] =
        serde_json::json!({"require_registry_approved": true});
    policy["phases"]["local_preferences"] = serde_json::json!({
        "unapproved_primary": "registry_primary", "unapproved_background": "clear",
        "telemetry_event": "model_preferences_reconciled"
    });
    policy["invariants"]["dynamic_model_registry"]["require_authenticated"] =
        serde_json::json!(false);
    std::fs::write(&path, policy.to_string()).unwrap();
    crate::env::set_var("JCODE_ROUTING_POLICY", &path);
    assert!(crate::server::turn_failover::best_fit_router::Policy::load().is_some());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let provider: Arc<dyn Provider> = Arc::new(StaticDiscoveryProvider(Arc::new(
                std::sync::atomic::AtomicBool::new(false),
            )));
            let agent = Arc::new(Mutex::new(Agent::new(provider.clone(), Registry::empty())));
            assert!(!provider.model_capabilities_need_refresh());
            assert_eq!(provider.available_models_display(), vec!["static-fallback"]);
            let mut events = crate::bus::Bus::global().subscribe();
            super::super::spawn_model_prefetch_update(provider.clone(), agent.clone());
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                loop {
                    if matches!(
                        events.recv().await.unwrap(),
                        crate::bus::BusEvent::ModelsUpdated
                    ) && provider.available_models_display().len() == 2
                    {
                        break;
                    }
                }
            })
            .await
            .expect("static fallback names must not suppress discovery or publication");
            let event =
                crate::server::provider_control::available_models_updated_event(&agent).await;
            let crate::protocol::ServerEvent::AvailableModelsUpdated {
                available_models, ..
            } = event
            else {
                panic!("expected picker catalog update")
            };
            assert!(
                available_models
                    .iter()
                    .any(|model| model == "newly-published-model")
            );
        });
}
