//! Server-side account router for clients that cannot run the TUI's
//! client-side countdown (Jcode Desktop and SDK clients via the harness API).
//!
//! The TUI catches a usage/rate-limit failure, picks the next pool-approved
//! route with the shared ranking, and resends after a cancellable countdown.
//! API clients only ever saw the raw error card. When a client opts in with
//! `supports_server_failover`, the server performs the same switch itself and
//! re-runs the failed turn on the new route, without duplicating the user
//! message. The same pool rules apply: the source must be in the auto-switch
//! pool, the target must be pool-approved, and `cross_provider_failover` must
//! be in countdown (automatic) mode.

use crate::agent::Agent;
use crate::protocol::ServerEvent;
use crate::provider::RouteSelection;
use jcode_provider_core::FailoverDecision;
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc};

/// Whether `error` is the kind of failure the account router should handle.
fn error_wants_failover(error: &str) -> bool {
    if crate::provider::parse_failover_prompt_message(error).is_some() {
        return true;
    }
    matches!(
        jcode_provider_core::classify_failover_error_message(error),
        FailoverDecision::RetryAndMarkUnavailable
    )
}

/// One planned switch: how to apply it and how to describe it.
pub(super) struct FailoverTarget {
    selection: RouteSelection,
    effort: Option<String>,
    pub spec: String,
    pub label: String,
}

/// Keep only registry-approved routes whose target can serve a policy effort.
/// Remote clients use registry capabilities here; the server rechecks its runtime.
pub fn qualify_failover_routes(
    routes: Vec<crate::provider::ModelRoute>,
    runtime: Option<&dyn crate::provider::Provider>,
    current: Option<&str>,
) -> Vec<(crate::provider::ModelRoute, Option<String>)> {
    let Some(policy) = best_fit_router::Policy::load() else {
        return Vec::new();
    };
    routes
        .into_iter()
        .filter_map(|route| {
            let effort = policy.failover_effort(&route, runtime, current)?;
            Some((route, effort))
        })
        .collect()
}

fn describe_route(route: &crate::provider::ModelRoute) -> String {
    let method = crate::provider::ModelRouteApiMethod::parse(&route.api_method).display_label();
    format!("{} via {} ({})", route.model, method, route.provider)
}

/// Pick the next pool-approved route for `agent` after `error`, or `None`
/// when automatic switching is disabled or nothing eligible remains.
pub(super) fn pick_failover_target(agent: &Agent, error: &str) -> Option<FailoverTarget> {
    if crate::config::Config::load()
        .provider
        .cross_provider_failover
        != crate::config::CrossProviderFailoverMode::Countdown
    {
        return None;
    }
    if !error_wants_failover(error) {
        return None;
    }
    // Best-fit policy: a 429/cap/timeout releases this session's sticky pins.
    if let (Some(policy), Some(reason)) = (
        best_fit_router::Policy::load(),
        best_fit_router::step_down_reason(error),
    ) {
        // Cross-process 120s breaker on the failing parent route (429/timeout only).
        let model = agent.provider_model();
        if let Some(r) = agent
            .model_routes()
            .iter()
            .find(|r| r.available && r.model == model)
        {
            let id = best_fit_router::route_id(r);
            if policy.trip(&id, reason) {
                best_fit_router::telemetry(serde_json::json!({
                    "event": "breaker_open", "route": id, "reason": reason,
                }));
            }
        }
        for tier in policy.tier_names() {
            if best_fit_router::step_down(&policy, agent.session_id(), tier, reason) {
                best_fit_router::telemetry(serde_json::json!({
                    "event": "step_down", "session_id": agent.session_id(), "tier": tier, "reason": reason,
                }));
            }
        }
    }
    let policy = best_fit_router::Policy::load()?;
    if !policy.requires_authenticated()
        && !super::provider_control::automatic_failover_source_is_pool_member(agent)
    {
        return None;
    }
    // Account exhaustion permits a capability-matched rotation.
    if best_fit_router::manual_pin(agent.session_id()).is_some() {
        if !jcode_provider_core::error_looks_like_credential_failure(error)
            && !(policy.requires_authenticated() && jcode_provider_core::is_rate_limit_error(error))
        {
            return None;
        }
        best_fit_router::clear_manual_pin(agent.session_id());
    }
    let all_routes = agent.model_routes();
    let current_method = agent.session_route_api_method();
    let source = all_routes.iter().find(|route| {
        route.model == agent.provider_model()
            && current_method
                .as_ref()
                .is_none_or(|method| method == &route.api_method)
    })?;
    let routes = policy.failover_routes(source, &all_routes);
    // Every entry point consumes the canonical candidate order.
    let source_key = jcode_provider_core::route_pool_key(&source.api_method);
    let provider = agent.provider_handle();
    let current = agent.provider_reasoning_effort();
    routes
        .iter()
        .filter(|route| {
            let spec = RouteSelection::from_model_route(route).routed_model_spec();
            (policy.requires_authenticated()
                || crate::provider::MultiProvider::is_failover_route_pool_approved(&spec))
                && jcode_provider_core::route_pool_key(&route.api_method) != source_key
        })
        .find_map(|route| {
            let effort =
                policy.failover_effort(route, Some(provider.as_ref()), current.as_deref())?;
            let selection = RouteSelection::from_model_route(route);
            Some(FailoverTarget {
                spec: selection.routed_model_spec(),
                selection,
                effort,
                label: describe_route(route),
            })
        })
}

/// Routed spec of the agent's current route.
pub(super) fn current_spec(agent: &Agent) -> String {
    let model = agent.provider_model();
    let method = agent.session_route_api_method();
    agent
        .model_routes()
        .iter()
        .find(|r| {
            r.model == model
                && method
                    .as_ref()
                    .is_none_or(|m| m.is_empty() || &r.api_method == m)
        })
        .map(|r| RouteSelection::from_model_route(r).routed_model_spec())
        .unwrap_or(model)
}

/// Client auto-switch requests carry no terminal failure evidence.
pub(super) fn manual_pin_veto(agent: &Agent, automatic: bool) -> Option<&'static str> {
    (automatic && best_fit_router::manual_pin(agent.session_id()).is_some())
        .then_some("an explicit model pin is active")
}

/// Apply a client route pick; a manual one (not automatic) becomes the session pin.
pub(super) fn set_route_recording_pin(
    agent: &mut Agent,
    selection: &RouteSelection,
    automatic: bool,
) -> anyhow::Result<()> {
    let policy = best_fit_router::Policy::load()
        .ok_or_else(|| anyhow::anyhow!("missing or invalid routing policy"))?;
    let provider = agent.provider_handle();
    let current = agent.provider_reasoning_effort();
    let effort = agent
        .model_routes()
        .iter()
        .find_map(|route| {
            if RouteSelection::from_model_route(route) != *selection {
                return None;
            }
            policy.failover_effort(route, Some(provider.as_ref()), current.as_deref())
        })
        .ok_or_else(|| {
            anyhow::anyhow!("requested route is not registry approved or has no compatible effort")
        })?;
    agent.set_route_selection(selection)?;
    if let Some(effort) = effort {
        agent.set_validated_reasoning_effort(&effort)?;
    }
    record_manual_pin(agent, selection, automatic);
    Ok(())
}

/// Persist a user's manual route pick as the session pin; an automatic
/// (client-driven limit) switch records its trigger instead.
pub(super) fn record_manual_pin(agent: &Agent, selection: &RouteSelection, automatic: bool) {
    if automatic {
        best_fit_router::record_trigger(
            agent.session_id(),
            "rate_limit_429",
            &selection.routed_model_spec(),
        );
        return;
    }
    let spec = selection.routed_model_spec();
    let route = agent
        .model_routes()
        .iter()
        .find(|r| RouteSelection::from_model_route(r).routed_model_spec() == spec)
        .map(best_fit_router::route_id)
        .unwrap_or_else(|| format!("{}@{}", selection.model, selection.api_method));
    best_fit_router::set_manual_pin(agent.session_id(), &spec, &route);
    best_fit_router::record_trigger(agent.session_id(), "manual_pin", &spec);
}

/// Apply a bare `/model <name>` pick and persist it as the session pin:
/// SetModel only ever comes from the picker or `/model`, an explicit choice.
pub(super) fn set_model_recording_pin(agent: &mut Agent, model: &str) -> anyhow::Result<()> {
    let policy = best_fit_router::Policy::load()
        .ok_or_else(|| anyhow::anyhow!("missing or invalid routing policy"))?;
    anyhow::ensure!(
        agent.model_routes().iter().any(|route| {
            policy.registry_approved(route)
                && (route.model == model
                    || RouteSelection::from_model_route(route).routed_model_spec() == model)
        }),
        "requested model is not registry approved: {model}"
    );
    agent.set_model(model)?;
    let spec = current_spec(agent);
    let model = agent.provider_model();
    let route = agent
        .model_routes()
        .iter()
        .find(|r| {
            r.model == model && RouteSelection::from_model_route(r).routed_model_spec() == spec
        })
        .map(best_fit_router::route_id)
        .unwrap_or_else(|| spec.clone());
    best_fit_router::set_manual_pin(agent.session_id(), &spec, &route);
    best_fit_router::record_trigger(agent.session_id(), "manual_pin", &spec);
    Ok(())
}

/// At turn entry: once a throttled pin's cooldown has expired, switch back to
/// the pinned route; always publish the selection status line.
pub(super) fn restore_manual_pin(agent: &mut Agent, event_tx: &mpsc::UnboundedSender<ServerEvent>) {
    let Some((spec, _, until)) = best_fit_router::manual_pin(agent.session_id()) else {
        return;
    };
    if until.is_none() && current_spec(agent) != spec {
        let policy = best_fit_router::Policy::load();
        let provider = agent.provider_handle();
        let current = agent.provider_reasoning_effort();
        let route = agent.model_routes().into_iter().find_map(|route| {
            if RouteSelection::from_model_route(&route).routed_model_spec() != spec {
                return None;
            }
            let effort = policy.as_ref()?.failover_effort(
                &route,
                Some(provider.as_ref()),
                current.as_deref(),
            )?;
            Some((route, effort))
        });
        if let Some((route, effort)) = route {
            let target = FailoverTarget {
                selection: RouteSelection::from_model_route(&route),
                effort,
                label: describe_route(&route),
                spec: spec.clone(),
            };
            match apply_failover_target(agent, &target, event_tx) {
                Ok(()) => {
                    best_fit_router::record_trigger(agent.session_id(), "cooldown_recovered", &spec)
                }
                Err(e) => {
                    crate::logging::warn(&format!("manual pin restore to {spec} failed: {e}"))
                }
            }
        }
    }
    // Status line is advisory; a closed client channel just drops it. It carries the
    // recorded trigger so no switch is ever silent: `... [via rate_limit_429]`.
    let policy = best_fit_router::Policy::load();
    let mut detail = best_fit_router::selection_status(
        agent.session_id(),
        &current_spec(agent),
        policy
            .as_ref()
            .map_or("", |policy| policy.classify_spawn("")),
    );
    if let Some((trigger, _)) = best_fit_router::last_trigger(agent.session_id()) {
        detail.push_str(&format!(" [via {trigger}]"));
    }
    if event_tx.send(ServerEvent::StatusDetail { detail }).is_err() {
        crate::logging::warn("selection status: client channel closed");
    }
}

/// Apply `target` to the agent and tell every attached client.
pub(super) fn apply_failover_target(
    agent: &mut Agent,
    target: &FailoverTarget,
    event_tx: &mpsc::UnboundedSender<ServerEvent>,
) -> anyhow::Result<()> {
    agent.set_route_selection(&target.selection)?;
    if let Some(effort) = target.effort.as_deref() {
        agent.set_validated_reasoning_effort(effort)?;
    }
    agent.reset_provider_session();
    crate::telemetry::record_model_switch();
    crate::logging::event_info(
        "server_account_failover",
        vec![
            ("target", target.spec.clone()),
            ("model", agent.provider_model()),
            ("provider", agent.provider_name()),
        ],
    );
    let _ = event_tx.send(ServerEvent::ModelChanged {
        id: 0,
        model: agent.provider_model(),
        provider_name: Some(agent.provider_name()),
        context_window: Some(agent.provider_context_window() as u64),
        error: None,
        resolved_credential: agent.active_resolved_credential(),
        provider_oauth_email: super::provider_oauth_email(agent.provider_handle().as_ref()),
        provider_oauth_account_label: agent.provider_handle().serving_oauth_account_label(),
        reasoning_effort: agent.provider_reasoning_effort(),
    });
    let _ = event_tx.send(ServerEvent::ConnectionPhase {
        phase: format!("retrying on {}", target.label),
    });
    Ok(())
}

/// Run a message turn, and when enabled, transparently fail over to the next
/// pool-approved account and retry the same turn on a usage/rate-limit error.
#[cfg(test)]
pub(super) async fn process_message_with_server_failover(
    agent: Arc<Mutex<Agent>>,
    content: &str,
    images: Vec<(String, String)>,
    system_reminder: Option<String>,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
    enabled: bool,
) -> anyhow::Result<()> {
    let lease = agent.lock().await.claim_server_turn()?;
    process_reserved_message_with_server_failover(
        agent,
        &lease,
        content,
        images,
        system_reminder,
        event_tx,
        enabled,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn process_reserved_message_with_server_failover(
    agent: Arc<Mutex<Agent>>,
    lease: &crate::agent::TurnLease,
    content: &str,
    images: Vec<(String, String)>,
    system_reminder: Option<String>,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
    enabled: bool,
    response_schema: Option<serde_json::Value>,
) -> anyhow::Result<()> {
    let reminder = system_reminder.clone();
    let mut guard = agent.lock().await;
    restore_manual_pin(&mut guard, &event_tx);
    let result = super::client_lifecycle::process_reserved_message_streaming_mpsc_with_schema(
        &mut guard,
        lease,
        content,
        images,
        system_reminder,
        event_tx.clone(),
        response_schema.clone(),
    )
    .await;
    if !enabled && result.is_err() {
        return result;
    }
    retry_turn_with_server_failover(
        &mut guard,
        lease,
        result,
        reminder,
        event_tx.clone(),
        response_schema,
    )
    .await?;
    super::runtime_ssh_loops::run_reserved_followups(&mut guard, lease, event_tx).await
}

/// Server-initiated turn (swarm spawn/assign, wake, headless reload recovery)
/// on an already locked agent. No client runs a countdown for these turns, so
/// the server always applies the account router itself.
#[cfg(test)]
pub(super) async fn process_locked_message_with_server_failover(
    agent: &mut Agent,
    content: &str,
    images: Vec<(String, String)>,
    system_reminder: Option<String>,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
) -> anyhow::Result<()> {
    let lease = agent.claim_server_turn()?;
    process_reserved_locked_message_with_server_failover(
        agent,
        &lease,
        content,
        images,
        system_reminder,
        event_tx,
    )
    .await
}

pub(super) async fn process_reserved_locked_message_with_server_failover(
    agent: &mut Agent,
    lease: &crate::agent::TurnLease,
    content: &str,
    images: Vec<(String, String)>,
    system_reminder: Option<String>,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
) -> anyhow::Result<()> {
    agent.validate_server_turn(lease)?;
    restore_manual_pin(agent, &event_tx);
    let reminder = system_reminder.clone();
    let result = super::client_lifecycle::process_reserved_message_streaming_mpsc(
        agent,
        lease,
        content,
        images,
        system_reminder,
        event_tx.clone(),
    )
    .await;
    retry_turn_with_server_failover(agent, lease, result, reminder, event_tx.clone(), None).await?;
    super::runtime_ssh_loops::run_reserved_followups(agent, lease, event_tx).await
}

/// [`process_locked_message_with_server_failover`] for callers holding an
/// `Arc<Mutex<Agent>>`.
#[cfg(test)]
pub(super) async fn process_server_initiated_message(
    agent: Arc<Mutex<Agent>>,
    content: &str,
    images: Vec<(String, String)>,
    system_reminder: Option<String>,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
) -> anyhow::Result<()> {
    let mut guard = agent.lock().await;
    process_locked_message_with_server_failover(
        &mut guard,
        content,
        images,
        system_reminder,
        event_tx,
    )
    .await
}

/// Given the result of a turn attempt, switch to the next pool-approved
/// account and re-run the same turn while it keeps failing with a
/// usage/rate-limit error.
pub(super) async fn retry_turn_with_server_failover(
    agent: &mut Agent,
    lease: &crate::agent::TurnLease,
    mut result: anyhow::Result<()>,
    reminder: Option<String>,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
    response_schema: Option<serde_json::Value>,
) -> anyhow::Result<()> {
    agent.validate_server_turn(lease)?;
    let mut attempted = std::collections::HashSet::from([current_spec(agent)]);
    while let Err(error) = &result {
        let message = crate::util::format_error_chain(error);
        // Only retry a turn whose last persisted message is still the
        // request (user prompt or tool results). Never re-ask after the
        // model already produced a partial reply.
        if agent.last_message_role() != Some(crate::message::Role::User) {
            break;
        }
        super::account_usage::refresh_for_routing().await;
        let Some(target) = pick_failover_target(agent, &message) else {
            break;
        };
        if !attempted.insert(target.spec.clone()) {
            break;
        }
        if let Err(switch_error) = apply_failover_target(agent, &target, &event_tx) {
            crate::logging::warn(&format!(
                "Server account failover to {} failed: {switch_error}",
                target.spec
            ));
            break;
        }
        best_fit_router::record_trigger(agent.session_id(), "rate_limit_429", &target.spec);
        result = agent
            .continue_turn_after_failover(
                lease,
                reminder.clone(),
                event_tx.clone(),
                response_schema.clone(),
            )
            .await;
    }
    result
}

#[path = "best_fit_router.rs"]
pub(crate) mod best_fit_router;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_limits_and_router_prompts_want_failover() {
        assert!(error_wants_failover(
            "The usage limit has been reached (usage_limit_reached)"
        ));
        assert!(error_wants_failover("HTTP 429 Too Many Requests"));
        let prompt = jcode_provider_core::ProviderFailoverPrompt {
            from_provider: "openai".into(),
            from_label: "OpenAI (a)".into(),
            to_provider: "openai".into(),
            to_label: "OpenAI (b)".into(),
            target_route: Some("openai-oauth@b:fixture-backup-model".into()),
            reason: "usage limit".into(),
            estimated_input_chars: 0,
            estimated_input_tokens: 0,
        };
        assert!(error_wants_failover(&prompt.to_error_message()));
    }

    use crate::message::{Message, StreamEvent, ToolDefinition};
    use crate::provider::{EventStream, ModelRoute, Provider};
    use async_trait::async_trait;
    use std::sync::Mutex as StdMutex;

    /// Fails with a usage limit while on the Anthropic API key, succeeds once
    /// the route switches to the OpenAI API key.
    #[derive(Clone)]
    struct TwoAccountProvider {
        on_openai: Arc<StdMutex<bool>>,
        calls: Arc<StdMutex<Vec<(bool, usize)>>>,
    }

    #[async_trait]
    impl Provider for TwoAccountProvider {
        async fn complete(
            &self,
            messages: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> anyhow::Result<EventStream> {
            let on_openai = *self.on_openai.lock().unwrap();
            self.calls.lock().unwrap().push((on_openai, messages.len()));
            if !on_openai {
                anyhow::bail!("HTTP 429: usage_limit_reached for this account");
            }
            let events = vec![
                Ok(StreamEvent::TextDelta("answered on backup".into())),
                Ok(StreamEvent::MessageEnd { stop_reason: None }),
            ];
            Ok(Box::pin(futures::stream::iter(events)))
        }
        fn name(&self) -> &str {
            if *self.on_openai.lock().unwrap() {
                "OpenAI"
            } else {
                "Claude"
            }
        }
        fn model(&self) -> String {
            if *self.on_openai.lock().unwrap() {
                "fixture-backup-model".into()
            } else {
                "fixture-source-model".into()
            }
        }
        fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
            Some(jcode_provider_core::ResolvedCredential::ApiKey)
        }
        fn set_model(&self, model: &str) -> anyhow::Result<()> {
            *self.on_openai.lock().unwrap() = model.starts_with("openai-api:");
            Ok(())
        }
        fn model_routes(&self) -> Vec<ModelRoute> {
            vec![
                ModelRoute {
                    model: "fixture-source-model".into(),
                    provider: "Claude".into(),
                    api_method: "anthropic-api".into(),
                    available: true,
                    detail: String::new(),
                    cheapness: None,
                    usage: None,
                },
                ModelRoute {
                    model: "fixture-backup-model".into(),
                    provider: "OpenAI".into(),
                    api_method: "openai-api".into(),
                    available: true,
                    detail: String::new(),
                    cheapness: None,
                    usage: None,
                },
            ]
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(self.clone())
        }
    }

    #[test]
    fn usage_limit_switches_pool_account_and_retries_same_turn() {
        let fixture = best_fit_router::QuotaFixture::new();
        fixture.configure_routes(
            &TwoAccountProvider {
                on_openai: Arc::new(StdMutex::new(false)),
                calls: Arc::new(StdMutex::new(Vec::new())),
            }
            .model_routes(),
        );
        // Serialize process-wide environment outside the asynchronous runtime.
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(async {
                let pool = crate::auth::account_pool::AccountPool {
                    members: vec!["anthropic-api".into(), "openai-api".into()],
                    ..Default::default()
                };
                pool.save().unwrap();

                let provider = TwoAccountProvider {
                    on_openai: Arc::new(StdMutex::new(false)),
                    calls: Arc::new(StdMutex::new(Vec::new())),
                };
                let provider_dyn: Arc<dyn Provider> = Arc::new(provider.clone());
                let registry = crate::tool::Registry::new(Arc::clone(&provider_dyn)).await;
                let session = crate::session::Session::create_with_id(
                    "session_server_failover".into(),
                    None,
                    None,
                );
                let agent = Arc::new(Mutex::new(Agent::new_with_session(
                    provider_dyn,
                    registry,
                    session,
                    None,
                )));
                let (tx, mut rx) = mpsc::unbounded_channel();

                let result = process_message_with_server_failover(
                    Arc::clone(&agent),
                    "hello",
                    Vec::new(),
                    None,
                    tx,
                    true,
                )
                .await;

                let mut events = Vec::new();
                while let Ok(event) = rx.try_recv() {
                    events.push(event);
                }
                let calls = provider.calls.lock().unwrap().clone();
                let user_messages = agent
                    .lock()
                    .await
                    .messages()
                    .iter()
                    .filter(|message| {
                        message.role == crate::message::Role::User
                            && message.content.iter().any(|block| {
                                matches!(block, crate::message::ContentBlock::Text { text, .. }
                                if text.contains("hello"))
                            })
                    })
                    .count();

                assert!(
                    result.is_ok(),
                    "turn should succeed after failover: {result:?}"
                );
                assert_eq!(
                    calls.iter().map(|(openai, _)| *openai).collect::<Vec<_>>(),
                    vec![false, true],
                    "one failed request on the source, one retry on the target"
                );
                assert_eq!(calls[0].1, calls[1].1, "retry must resend the same history");
                assert_eq!(user_messages, 1, "the user message must not be duplicated");
                assert!(events.iter().any(|event| matches!(
                    event,
                    ServerEvent::ModelChanged { model, error: None, .. } if model == "fixture-backup-model"
                )));
                assert!(events.iter().any(|event| matches!(
                    event,
                    ServerEvent::ConnectionPhase { phase } if phase.starts_with("retrying on")
                )));
            });
    }

    #[test]
    fn server_initiated_turns_always_use_account_router() {
        let fixture = best_fit_router::QuotaFixture::new();
        fixture.configure_routes(
            &TwoAccountProvider {
                on_openai: Arc::new(StdMutex::new(false)),
                calls: Arc::new(StdMutex::new(Vec::new())),
            }
            .model_routes(),
        );
        // Serialize process-wide environment outside the asynchronous runtime.
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(async {
                let pool = crate::auth::account_pool::AccountPool {
                    members: vec!["anthropic-api".into(), "openai-api".into()],
                    ..Default::default()
                };
                pool.save().unwrap();

                let provider = TwoAccountProvider {
                    on_openai: Arc::new(StdMutex::new(false)),
                    calls: Arc::new(StdMutex::new(Vec::new())),
                };
                let provider_dyn: Arc<dyn Provider> = Arc::new(provider.clone());
                let registry = crate::tool::Registry::new(Arc::clone(&provider_dyn)).await;
                let session = crate::session::Session::create_with_id(
                    "session_swarm_failover".into(),
                    None,
                    None,
                );
                let agent = Arc::new(Mutex::new(Agent::new_with_session(
                    provider_dyn,
                    registry,
                    session,
                    None,
                )));
                let (tx, _rx) = mpsc::unbounded_channel();
                let result = process_server_initiated_message(
                    Arc::clone(&agent),
                    "swarm task",
                    Vec::new(),
                    None,
                    tx,
                )
                .await;
                let calls = provider.calls.lock().unwrap().clone();

                assert!(result.is_ok(), "worker turn should fail over: {result:?}");
                assert_eq!(
                    calls.iter().map(|(openai, _)| *openai).collect::<Vec<_>>(),
                    vec![false, true]
                );
            });
    }

    #[test]
    fn disabled_clients_keep_the_original_error() {
        let fixture = best_fit_router::QuotaFixture::new();
        fixture.configure_routes(
            &TwoAccountProvider {
                on_openai: Arc::new(StdMutex::new(false)),
                calls: Arc::new(StdMutex::new(Vec::new())),
            }
            .model_routes(),
        );
        // Serialize process-wide environment outside the asynchronous runtime.
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(async {
                let provider = TwoAccountProvider {
                    on_openai: Arc::new(StdMutex::new(false)),
                    calls: Arc::new(StdMutex::new(Vec::new())),
                };
                let provider_dyn: Arc<dyn Provider> = Arc::new(provider.clone());
                let registry = crate::tool::Registry::new(Arc::clone(&provider_dyn)).await;
                let agent = Arc::new(Mutex::new(Agent::new(provider_dyn, registry)));
                let (tx, _rx) = mpsc::unbounded_channel();
                let result = process_message_with_server_failover(
                    agent,
                    "hello",
                    Vec::new(),
                    None,
                    tx,
                    false,
                )
                .await;
                assert!(result.is_err());
                assert_eq!(provider.calls.lock().unwrap().len(), 1);
            });
    }

    #[test]
    fn context_and_generic_errors_do_not_switch_accounts() {
        // Context overflows are handled by compaction, not account switching.
        assert!(!error_wants_failover("context length exceeded"));
        assert!(!error_wants_failover("stream closed unexpectedly"));
    }
}
