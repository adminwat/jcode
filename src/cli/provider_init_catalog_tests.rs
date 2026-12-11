use super::*;

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::await_holding_lock,
    reason = "provider initialization uses process-global environment"
)]
async fn catalog_discovery_does_not_require_session_registry_admission() {
    let _guard = lock_env();
    let _env_guard = crate::storage::lock_test_env();
    let directory = TempDir::new().unwrap();
    let policy = directory.path().join("routing-policy.json");
    std::fs::write(&policy, "{}").unwrap();
    let keys = [
        "JCODE_HOME",
        "JCODE_ROUTING_POLICY",
        "OPENAI_API_KEY",
        "JCODE_PROVIDER_PROFILE_ACTIVE",
        "JCODE_PROVIDER_PROFILE_NAME",
        "JCODE_NAMED_PROVIDER_PROFILE",
        "JCODE_RUNTIME_PROVIDER",
        "JCODE_ACTIVE_PROVIDER",
        "JCODE_INITIAL_PROVIDER_EXPLICIT",
    ];
    let saved: Vec<_> = keys
        .iter()
        .map(|key| (*key, std::env::var_os(key)))
        .collect();
    for key in keys {
        crate::env::remove_var(key);
    }
    crate::env::set_var("JCODE_HOME", directory.path());
    crate::env::set_var("JCODE_ROUTING_POLICY", &policy);
    crate::env::set_var("OPENAI_API_KEY", "test-catalog-only");
    crate::config::invalidate_config_cache();
    crate::auth::AuthStatus::invalidate_cache();
    let discovery = init_provider_for_catalog(&ProviderChoice::OpenaiApi, None).await;
    let session = init_provider_for_validation(&ProviderChoice::OpenaiApi, None).await;
    let policy_after = std::env::var_os("JCODE_ROUTING_POLICY");
    for (key, value) in saved {
        match value {
            Some(value) => crate::env::set_var(key, value),
            None => crate::env::remove_var(key),
        }
    }
    crate::config::invalidate_config_cache();
    crate::auth::AuthStatus::invalidate_cache();
    assert!(
        discovery.is_ok(),
        "catalog bootstrap failed: {:?}",
        discovery.err()
    );
    assert_eq!(policy_after.as_deref(), Some(policy.as_os_str()));
    let error = session
        .err()
        .expect("invalid registry must reject a session");
    assert!(
        error
            .to_string()
            .contains("missing or invalid routing policy"),
        "{error}"
    );
}
