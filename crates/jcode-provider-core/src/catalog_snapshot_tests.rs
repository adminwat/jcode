use super::*;

#[test]
fn picker_policy_snapshot_roundtrip_and_invalid_metadata_fail_closed() {
    let policy = serde_json::json!({
        "effort": "high",
        "ranked_routes": [["future-model", "remote-provider", "remote-catalog"]]
    });
    let snapshot: ModelCatalogSnapshot = serde_json::from_value(serde_json::json!({
        "available_models": ["future-model"], "picker_policy": policy
    }))
    .unwrap();
    assert_eq!(
        serde_json::to_value(&snapshot).unwrap()["picker_policy"],
        policy
    );
    for invalid in [
        serde_json::Value::Null,
        serde_json::json!(true),
        serde_json::json!({"effort": "", "ranked_routes": []}),
        serde_json::json!({"effort": "\n", "ranked_routes": []}),
        serde_json::json!({"effort": "high", "ranked_routes": [["", "p", "a"]]}),
        serde_json::json!({"effort": "high", "ranked_routes": [["m", "p", "a"], ["m", "p", "a"]]}),
    ] {
        let snapshot: ModelCatalogSnapshot = serde_json::from_value(serde_json::json!({
            "available_models": ["future-model"], "picker_policy": invalid
        }))
        .unwrap();
        assert!(
            serde_json::to_value(&snapshot)
                .unwrap()
                .get("picker_policy")
                .is_none()
        );
        assert_eq!(snapshot.available_models, ["future-model"]);
    }
    let legacy: ModelCatalogSnapshot = serde_json::from_str("{}").unwrap();
    assert!(
        serde_json::to_value(legacy)
            .unwrap()
            .get("picker_policy")
            .is_none()
    );
}

#[test]
fn picker_wire_accepts_server_resolved_effort_without_a_shadow_ladder() {
    for effort in ["none", "minimal", "low", "medium", "registry-defined-tier"] {
        let policy = ModelPickerPolicy {
            effort: effort.into(),
            ranked_routes: vec![("model".into(), "provider".into(), "catalog".into())],
        };
        assert!(policy.is_valid(), "server owns effort admission: {effort}");
        let snapshot: ModelCatalogSnapshot = serde_json::from_value(serde_json::json!({
            "picker_policy": policy
        }))
        .unwrap();
        assert_eq!(snapshot.picker_policy.unwrap(), policy);
    }
}

#[derive(Clone)]
struct CatalogProvider;

#[async_trait]
impl Provider for CatalogProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::bail!("unused")
    }
    fn name(&self) -> &str {
        "catalog-test"
    }
    fn model(&self) -> String {
        "future-model-2099".into()
    }
    fn available_models_display(&self) -> Vec<String> {
        vec![self.model()]
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

#[derive(Clone)]
struct CombinedCatalogProvider;

#[async_trait]
impl Provider for CombinedCatalogProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::bail!("unused")
    }
    fn name(&self) -> &str {
        "combined-test"
    }
    fn available_models_display(&self) -> Vec<String> {
        panic!("separate lookup")
    }
    fn model_routes(&self) -> Vec<ModelRoute> {
        panic!("separate lookup")
    }
    fn model_catalog_snapshot(&self) -> ModelCatalogSnapshot {
        ModelCatalogSnapshot::new(
            Some("combined".into()),
            Some("future-model-2100".into()),
            vec!["future-model-2100".into()],
            vec![],
        )
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

#[test]
fn default_catalog_snapshot_preserves_legacy_fields() {
    let provider = CatalogProvider;
    let expected = ModelCatalogSnapshot::new(
        Some(provider.display_name()),
        Some(provider.model()),
        provider.available_models_display(),
        provider.model_routes(),
    );
    assert_eq!(ModelCatalogSnapshot::from_provider(&provider), expected);
}

#[test]
fn catalog_snapshot_dispatches_combined_hook_through_trait_object() {
    let provider: Arc<dyn Provider> = Arc::new(CombinedCatalogProvider);
    let snapshot = ModelCatalogSnapshot::from_provider(provider.as_ref());
    assert_eq!(snapshot.provider_name.as_deref(), Some("combined"));
    assert_eq!(snapshot.available_models, ["future-model-2100"]);
    let mut changed = snapshot;
    changed.available_models.clear();
    assert_eq!(
        ModelCatalogSnapshot::from_provider(provider.as_ref())
            .available_models
            .len(),
        1
    );
}
