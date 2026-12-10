use super::*;

#[test]
fn reconcile_model_preferences_preserves_approved_and_unrelated_settings() {
    let _guard = crate::storage::lock_test_env();
    let previous = std::env::var_os("JCODE_HOME");
    let home = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("JCODE_HOME", home.path()) };
    invalidate_config_cache();
    std::fs::write(
        Config::path().unwrap(),
        "[provider]\ndefault_model = 'retired'\n[agents]\nswarm_model = 'approved-worker'\nmemory_model = 'retired'\n[autoreview]\nmodel = 'retired'\n[autojudge]\nmodel = 'retired'\n[ambient]\nmodel = 'retired'\n[features]\nupdate_channel = 'stable'\n",
    ).unwrap();
    let changes = Config::reconcile_model_preferences("primary", "route", |model| {
        model == "approved-worker" || model == "primary"
    })
    .unwrap();
    assert_eq!(changes.len(), 5);
    let before_rejection = std::fs::read_to_string(Config::path().unwrap()).unwrap();
    assert!(Config::reconcile_model_preferences("unapproved", "route", |_| false).is_err());
    assert_eq!(
        std::fs::read_to_string(Config::path().unwrap()).unwrap(),
        before_rejection
    );
    let saved = Config::load_for_update().unwrap();
    assert_eq!(saved.provider.default_model.as_deref(), Some("primary"));
    assert_eq!(saved.provider.default_provider.as_deref(), Some("route"));
    assert_eq!(saved.agents.swarm_model.as_deref(), Some("approved-worker"));
    assert!(saved.agents.memory_model.is_none());
    assert!(saved.autoreview.model.is_none());
    assert!(saved.autojudge.model.is_none());
    assert!(saved.ambient.model.is_none());
    assert_eq!(saved.features.update_channel, UpdateChannel::Stable);
    assert!(
        Config::reconcile_model_preferences("primary", "route", |_| true)
            .unwrap()
            .is_empty()
    );
    std::fs::write(Config::path().unwrap(), "[broken").unwrap();
    assert!(Config::reconcile_model_preferences("primary", "route", |_| true).is_err());
    assert_eq!(
        std::fs::read_to_string(Config::path().unwrap()).unwrap(),
        "[broken"
    );
    unsafe {
        match previous {
            Some(value) => std::env::set_var("JCODE_HOME", value),
            None => std::env::remove_var("JCODE_HOME"),
        }
    }
    invalidate_config_cache();
}
