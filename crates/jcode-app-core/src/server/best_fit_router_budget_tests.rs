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
