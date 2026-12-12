use super::*;

pub(crate) struct QuotaFixture {
    _home: crate::auth::test_sandbox::AuthTestSandbox,
    previous: Option<std::ffi::OsString>,
}

impl QuotaFixture {
    pub(crate) fn new() -> Self {
        let home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let path = home.root().join("routing-policy.json");
        let mut policy: Value =
            serde_json::from_str(include_str!("best_fit_router_fixture.json")).unwrap();
        let directive: Value = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/directive-policy.json"
        ))
        .unwrap();
        policy["invariants"]["directive"] = directive["invariants"]["directive"].clone();
        policy["invariants"]["dynamic_model_registry"]["require_authenticated"] =
            serde_json::json!(true);
        policy["phases"]["startup_effort_normalization"] =
            serde_json::json!({"require_registry_approved": true});
        policy["phases"]["startup_phase"] = serde_json::json!("planning");
        policy["phases"]["local_preferences"] = serde_json::json!({
            "unapproved_primary": "registry_primary", "unapproved_background": "clear",
            "telemetry_event": "model_preferences_reconciled"
        });
        std::fs::write(&path, policy.to_string()).unwrap();
        let previous = std::env::var_os("JCODE_ROUTING_POLICY");
        crate::env::set_var("JCODE_ROUTING_POLICY", path);
        assert!(
            Policy::load().is_some(),
            "quota fixture policy must be admitted"
        );
        Self {
            _home: home,
            previous,
        }
    }

    pub(crate) fn configure_routes(&self, routes: &[crate::provider::ModelRoute]) {
        self._home
            .write_env_file("anthropic.env", "ANTHROPIC_API_KEY", "fixture-only-source")
            .unwrap();
        self._home
            .write_env_file("openai.env", "OPENAI_API_KEY", "fixture-only-target")
            .unwrap();
        let path = self._home.root().join("routing-policy.json");
        let mut policy: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for route in routes {
            policy["models"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({
                    "approved": true, "deprecated": false, "provider": route.provider,
                    "model": route.model, "purpose": "synthetic failover fixture",
                    "capabilities": ["tools"], "task_profiles": ["general"],
                    "supported_effort_levels": [], "context_window": 200000
                }));
        }
        std::fs::write(path, policy.to_string()).unwrap();
    }

    pub(crate) fn report(&self, label: &str, five: &str, seven: &str) {
        let mut headers = reqwest::header::HeaderMap::new();
        let reset = (chrono::Utc::now() + chrono::Duration::days(2))
            .timestamp()
            .to_string();
        for (window, ratio) in [("5h", five), ("7d", seven)] {
            headers.insert(
                reqwest::header::HeaderName::from_bytes(
                    format!("anthropic-ratelimit-unified-{window}-utilization").as_bytes(),
                )
                .unwrap(),
                ratio.parse().unwrap(),
            );
            headers.insert(
                reqwest::header::HeaderName::from_bytes(
                    format!("anthropic-ratelimit-unified-{window}-reset").as_bytes(),
                )
                .unwrap(),
                reset.parse().unwrap(),
            );
        }
        crate::usage::record_anthropic_response_limits("quota-fixture", Some(label), &headers);
    }
}

impl Drop for QuotaFixture {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => crate::env::set_var("JCODE_ROUTING_POLICY", value),
            None => crate::env::remove_var("JCODE_ROUTING_POLICY"),
        }
    }
}

#[test]
fn authenticated_compatible_credentials_use_canonical_route_identity() {
    let fixture = QuotaFixture::new();
    fixture
        ._home
        .write_env_file(
            "openai-compatible.env",
            "OPENAI_COMPAT_API_KEY",
            "fixture-only",
        )
        .unwrap();
    let policy = Policy::load().unwrap();
    let route = crate::provider::ModelRoute {
        model: "fixture-model".into(),
        provider: "fixture-provider".into(),
        api_method: "openai-compatible:openai-compatible".into(),
        available: true,
        detail: String::new(),
        cheapness: None,
        usage: None,
    };
    assert_eq!(policy.authenticated_headroom(&route), Some(0.0));
    assert!(
        policy
            .authenticated_accounts
            .iter()
            .any(|account| { account.method == route.api_method && account.active })
    );
}

#[test]
fn quota_window_duration_requires_explicit_reported_duration() {
    for (label, expected) in [
        ("5h", 18000),
        ("7d", 604800),
        ("5-hour window", 18000),
        ("7-day window", 604800),
        ("90-second window", 90),
    ] {
        assert_eq!(quota_window_seconds(label), Some(expected));
    }
    for label in [
        "Monthly window",
        "primary",
        "5h model-specific",
        "0h",
        "18446744073709551615d",
        "invalidh",
        "-5h",
    ] {
        assert_eq!(quota_window_seconds(label), None);
    }
}
