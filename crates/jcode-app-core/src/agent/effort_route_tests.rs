use super::*;
use async_trait::async_trait;
use std::sync::Mutex as StdMutex;

/// A provider with a real effort ladder and the same "reject what is not on
/// it" behavior the production providers have.
pub(crate) struct LadderProvider {
    ladder: Vec<&'static str>,
    pub(crate) target_ladder: Option<Vec<&'static str>>,
    effort: StdMutex<Option<String>>,
    model: StdMutex<String>,
    quota_account: Option<String>,
    /// Effort each `complete` call was made with, in order.
    requests: Arc<StdMutex<Vec<Option<String>>>>,
}

impl LadderProvider {
    pub(crate) fn new(ladder: Vec<&'static str>, effort: Option<&str>) -> Self {
        Self {
            ladder,
            target_ladder: None,
            effort: StdMutex::new(effort.map(str::to_string)),
            model: StdMutex::new("ladder-model".into()),
            quota_account: None,
            requests: Arc::new(StdMutex::new(Vec::new())),
        }
    }
}

#[async_trait]
impl Provider for LadderProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        self.requests
            .lock()
            .unwrap()
            .push(self.effort.lock().unwrap().clone());
        anyhow::bail!("ladder provider records the request effort and stops the turn")
    }
    fn name(&self) -> &str {
        if self.quota_account.is_some() {
            "anthropic"
        } else {
            "ladder"
        }
    }
    fn oauth_account_label(&self) -> Option<String> {
        self.quota_account.clone()
    }
    fn model(&self) -> String {
        self.model.lock().unwrap().clone()
    }
    fn set_model(&self, model: &str) -> Result<()> {
        *self.model.lock().unwrap() = model.to_string();
        Ok(())
    }
    fn model_routes(&self) -> Vec<crate::provider::ModelRoute> {
        [
            ("ladder-model", true),
            ("policy-model", true),
            ("unavailable-model", false),
        ]
        .into_iter()
        .map(|(model, available)| crate::provider::ModelRoute {
            model: model.into(),
            provider: self.name().into(),
            api_method: "fixture".into(),
            available,
            detail: String::new(),
            cheapness: None,
            usage: None,
        })
        .collect()
    }
    fn reasoning_effort(&self) -> Option<String> {
        self.effort.lock().unwrap().clone()
    }
    fn set_reasoning_effort(&self, effort: &str) -> Result<()> {
        anyhow::ensure!(
            self.available_efforts().contains(&effort),
            "provider refused {effort}"
        );
        *self.effort.lock().unwrap() = Some(effort.to_string());
        Ok(())
    }
    fn available_efforts(&self) -> Vec<&'static str> {
        if self.model() == "policy-model" {
            if let Some(ladder) = &self.target_ladder {
                return ladder.clone();
            }
        }
        self.ladder.clone()
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            ladder: self.ladder.clone(),
            target_ladder: self.target_ladder.clone(),
            effort: StdMutex::new(self.reasoning_effort()),
            model: StdMutex::new(self.model()),
            quota_account: self.quota_account.clone(),
            requests: Arc::clone(&self.requests),
        })
    }
}

#[tokio::test]
async fn live_turn_quota_consumer_lowers_reported_quota_but_not_unknown() {
    use crate::server::turn_failover::best_fit_router::QuotaFixture;
    let fixture = QuotaFixture::new();
    let mut provider = LadderProvider::new(vec!["low", "medium", "high"], Some("high"));
    provider.quota_account = Some("live-quota-consumer".into());
    let provider = Arc::new(provider);
    let mut agent = agent_with(Arc::clone(&provider)).await;

    // No report is not an exhausted subscription.
    agent.apply_phase_effort("plan the migration");
    assert_eq!(provider.reasoning_effort().as_deref(), Some("high"));
    fixture.report("another-account", "0.99", "0.1");
    agent.apply_phase_effort("plan the migration");
    assert_eq!(provider.reasoning_effort().as_deref(), Some("high"));

    fixture.report("live-quota-consumer", "0.1", "0.1");
    agent.apply_phase_effort("plan the migration");
    assert_eq!(provider.reasoning_effort().as_deref(), Some("high"));
    fixture.report("live-quota-consumer", "0.99", "0.1");
    agent.apply_phase_effort("plan the migration");
    assert_eq!(provider.reasoning_effort().as_deref(), Some("medium"));
    assert_eq!(agent.session.reasoning_effort.as_deref(), Some("medium"));
}

pub(super) async fn agent_with(provider: Arc<LadderProvider>) -> Agent {
    let provider: Arc<dyn Provider> = provider;
    let registry = Registry::new(provider.clone()).await;
    Agent::new(provider, registry)
}

/// `JCODE_HOOK_PROMPT_ROUTE` pointed at one script that answers whatever
/// effort is in its answer file, reset on drop. One fixed command path: the
/// config cache re-reads env on a throttle, so swapping the path mid-test is
/// not what a live session does either.
#[cfg(unix)]
struct RouteHook {
    dir: tempfile::TempDir,
    previous: Option<std::ffi::OsString>,
}

#[cfg(unix)]
impl RouteHook {
    fn answering(effort: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("route.sh");
        let answer = dir.path().join("answer");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\ncat >/dev/null\necho run >> '{}'.runs\nprintf '{{\"hookSpecificOutput\":{{\"reasoningEffort\":\"%s\"}}}}' \"$(cat '{}')\"\n",
                answer.display(),
                answer.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let previous = std::env::var_os("JCODE_HOOK_PROMPT_ROUTE");
        crate::env::set_var("JCODE_HOOK_PROMPT_ROUTE", &path);
        // Outside jcode-base's own tests the config cache re-checks env on a
        // throttle; a live operator edit is picked up the same way.
        crate::config::invalidate_config_cache();
        let hook = Self { dir, previous };
        hook.answer(effort);
        hook
    }

    fn answer(&self, effort: &str) {
        std::fs::write(self.dir.path().join("answer"), effort).unwrap();
    }
}

#[cfg(unix)]
impl Drop for RouteHook {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(v) => crate::env::set_var("JCODE_HOOK_PROMPT_ROUTE", v),
            None => crate::env::remove_var("JCODE_HOOK_PROMPT_ROUTE"),
        }
        crate::config::invalidate_config_cache();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn prompt_route_hook_switches_effort_for_the_next_model_request() {
    // AuthTestSandbox holds the process-wide test env lock, which also
    // serializes the JCODE_HOOK_PROMPT_ROUTE override below.
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider = Arc::new(LadderProvider::new(
        vec!["low", "medium", "high"],
        Some("low"),
    ));
    let mut agent = agent_with(Arc::clone(&provider)).await;

    let hook = RouteHook::answering("high");
    let _ = agent.run_once_capture("plan the migration").await;
    assert_eq!(
        provider
            .requests
            .lock()
            .unwrap()
            .first()
            .cloned()
            .flatten()
            .as_deref(),
        Some("high"),
        "the turn's first model request must already run at the routed effort"
    );
    assert_eq!(agent.session.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(
        crate::session_effort::session_effort(agent.session_id()).as_deref(),
        Some("high"),
        "the socket-visible side table tracks the routed effort"
    );

    hook.answer("medium");
    let second = agent.run_once_capture("now a small fix").await;
    assert_eq!(
        provider.reasoning_effort().as_deref(),
        Some("medium"),
        "a later turn re-routes mid-session (turn result: {second:?}, hook runs: {:?})",
        std::fs::read_to_string(hook.dir.path().join("answer.runs"))
            .unwrap_or_default()
            .lines()
            .count()
    );
    assert_eq!(
        provider
            .requests
            .lock()
            .unwrap()
            .last()
            .cloned()
            .flatten()
            .as_deref(),
        Some("medium"),
        "a later turn re-routes mid-session"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn prompt_route_rejects_an_effort_the_provider_does_not_support() {
    // AuthTestSandbox holds the process-wide test env lock, which also
    // serializes the JCODE_HOOK_PROMPT_ROUTE override below.
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider = Arc::new(LadderProvider::new(vec!["low", "high"], Some("low")));
    let mut agent = agent_with(Arc::clone(&provider)).await;
    let session_before = agent.session.reasoning_effort.clone();

    let hook = RouteHook::answering("low");
    for bogus in ["xhigh", "turbo", "max"] {
        hook.answer(bogus);
        let _ = agent.run_once_capture("go").await;
        assert_eq!(
            provider.reasoning_effort().as_deref(),
            Some("low"),
            "{bogus} is not on the ladder, so the effort must not move"
        );
        assert_eq!(
            agent.session.reasoning_effort, session_before,
            "{bogus} must not be saved"
        );
    }
    // Control: the same hook path with a supported value does move it, so the
    // refusals above are the validation, not a hook that never ran.
    hook.answer("high");
    let _ = agent.run_once_capture("go").await;
    assert_eq!(provider.reasoning_effort().as_deref(), Some("high"));
}

#[tokio::test]
async fn validated_effort_fails_closed_before_touching_the_provider() {
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    // A provider that would accept anything: only the agent-side ladder check
    // stands between a bad value and the API request.
    struct Permissive(StdMutex<Option<String>>);
    #[async_trait]
    impl Provider for Permissive {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> Result<crate::provider::EventStream> {
            anyhow::bail!("unused")
        }
        fn name(&self) -> &str {
            "permissive"
        }
        fn model(&self) -> String {
            "m".into()
        }
        fn reasoning_effort(&self) -> Option<String> {
            self.0.lock().unwrap().clone()
        }
        fn set_reasoning_effort(&self, effort: &str) -> Result<()> {
            *self.0.lock().unwrap() = Some(effort.to_string());
            Ok(())
        }
        fn available_efforts(&self) -> Vec<&'static str> {
            vec!["low", "high"]
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(Permissive(StdMutex::new(self.reasoning_effort())))
        }
    }
    let provider: Arc<dyn Provider> = Arc::new(Permissive(StdMutex::new(Some("low".into()))));
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider.clone(), registry);

    let err = agent.set_validated_reasoning_effort("ultra").unwrap_err();
    assert!(err.to_string().contains("available: low, high"), "{err}");
    assert_eq!(provider.reasoning_effort().as_deref(), Some("low"));
    assert_eq!(
        agent
            .set_validated_reasoning_effort(" HIGH ")
            .unwrap()
            .as_deref(),
        Some("high")
    );
}

#[tokio::test]
async fn routed_effort_survives_compaction_and_session_restore() {
    // AuthTestSandbox holds the process-wide test env lock, which also
    // serializes the JCODE_HOOK_PROMPT_ROUTE override below.
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider = Arc::new(LadderProvider::new(
        vec!["low", "medium", "high"],
        Some("low"),
    ));
    let mut agent = agent_with(Arc::clone(&provider)).await;
    agent.set_validated_reasoning_effort("high").unwrap();
    agent
        .append_user_context_message("first turn", Vec::new())
        .unwrap();

    // Apply a compaction the way a completed summary lands: persisted state on
    // the session, saved to disk.
    agent.session.compaction = Some(crate::session::StoredCompactionState {
        summary_text: "summary".into(),
        openai_encrypted_content: None,
        covers_up_to_turn: 1,
        original_turn_count: 1,
        compacted_count: 1,
    });
    agent.note_compaction_applied();
    agent.session.save().unwrap();
    assert_eq!(agent.session.reasoning_effort.as_deref(), Some("high"));

    // A fresh process attaches the saved session to a provider that starts
    // at its own default: the routed effort is restored onto it.
    let session = crate::session::Session::load(agent.session_id()).unwrap();
    assert!(session.compaction.is_some(), "the session was compacted");
    let fresh = Arc::new(LadderProvider::new(
        vec!["low", "medium", "high"],
        Some("low"),
    ));
    let fresh_dyn: Arc<dyn Provider> = fresh.clone();
    let registry = Registry::new(fresh_dyn.clone()).await;
    let restored = Agent::new_with_session(fresh_dyn, registry, session, None);
    assert_eq!(fresh.reasoning_effort().as_deref(), Some("high"));
    assert_eq!(
        crate::session_effort::session_effort(restored.session_id()).as_deref(),
        Some("high")
    );
}
