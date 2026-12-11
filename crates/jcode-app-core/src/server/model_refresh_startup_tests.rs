use super::*;
use crate::provider::{ModelRoute, RouteSelection};
use std::sync::atomic::{AtomicUsize, Ordering};

struct StartupProbe {
    route: ModelRoute,
    selections: AtomicUsize,
}

#[async_trait::async_trait]
impl Provider for StartupProbe {
    async fn complete(
        &self,
        _: &[crate::message::Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<crate::provider::EventStream> {
        unreachable!("startup admission must not dispatch")
    }
    fn name(&self) -> &str {
        &self.route.provider
    }
    fn model(&self) -> String {
        self.route.model.clone()
    }
    fn model_routes(&self) -> Vec<ModelRoute> {
        vec![self.route.clone()]
    }
    fn set_route_selection(&self, _: &RouteSelection) -> anyhow::Result<()> {
        self.selections.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn fork(&self) -> Arc<dyn Provider> {
        unreachable!()
    }
}

#[test]
fn startup_reconciliation_preserves_approved_current_credentials() {
    let _guard = jcode_base::storage::lock_test_env();
    let directory = tempfile::tempdir().unwrap();
    let policy_path = directory.path().join("policy.json");
    let mut raw: serde_json::Value =
        serde_json::from_str(include_str!("best_fit_router_fixture.json")).unwrap();
    raw["phases"]["startup_phase"] = serde_json::json!("planning");
    raw["phases"]["startup_effort_normalization"] =
        serde_json::json!({"require_registry_approved":true});
    raw["phases"]["local_preferences"] = serde_json::json!({
        "unapproved_primary":"registry_primary", "unapproved_background":"clear",
        "telemetry_event":"model_preferences_reconciled"
    });
    std::fs::write(&policy_path, raw.to_string()).unwrap();
    let saved_policy = std::env::var_os("JCODE_ROUTING_POLICY");
    let saved_home = std::env::var_os("JCODE_HOME");
    jcode_base::env::set_var("JCODE_ROUTING_POLICY", &policy_path);
    jcode_base::env::set_var("JCODE_HOME", directory.path());
    let probe = StartupProbe {
        route: ModelRoute {
            model: raw["models"][2]["model"].as_str().unwrap().to_owned(),
            provider: raw["models"][2]["provider"].as_str().unwrap().to_owned(),
            api_method: "openai-oauth".into(),
            available: true,
            detail: "context ~1000000 tokens".into(),
            cheapness: None,
            usage: None,
        },
        selections: AtomicUsize::new(0),
    };
    let result = reconcile_startup_provider(&probe, None);
    let selections = probe.selections.load(Ordering::SeqCst);
    let rejected = reconcile_startup_provider(&probe, Some("retired-test-model")).is_err();
    for (key, saved) in [
        ("JCODE_ROUTING_POLICY", saved_policy),
        ("JCODE_HOME", saved_home),
    ] {
        match saved {
            Some(value) => jcode_base::env::set_var(key, value),
            None => jcode_base::env::remove_var(key),
        }
    }
    crate::config::Config::invalidate_cache();
    result.unwrap();
    assert_eq!(
        selections, 0,
        "approved startup must preserve its selected credential route"
    );
    assert!(rejected, "explicit unapproved models must fail closed");
    assert_eq!(probe.selections.load(Ordering::SeqCst), 0);
}
