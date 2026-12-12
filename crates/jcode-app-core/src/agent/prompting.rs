use super::Agent;
use crate::logging;
use crate::message::{Message, ToolDefinition};

impl Agent {
    fn cached_startup_context(
        &self,
        commands: &[String],
    ) -> Option<&crate::session::StoredStartupContext> {
        self.session.startup_context.as_ref().filter(|cached| {
            cached.session_id == self.session.id
                && cached.cwd == self.session.working_dir
                && cached.commands == commands
        })
    }

    pub(super) fn startup_context_ready(&self) -> bool {
        let commands = crate::hooks::hook_commands("startup_context");
        commands.is_empty() || self.cached_startup_context(&commands).is_some()
    }

    pub(crate) async fn ensure_startup_context(&mut self) -> anyhow::Result<()> {
        let routing_policy = crate::server::turn_failover::best_fit_router::Policy::load();
        anyhow::ensure!(
            crate::server::turn_failover::best_fit_router::policy_path().is_none()
                || routing_policy.is_some(),
            "Missing or invalid authenticated account policy"
        );
        if routing_policy.is_some_and(|policy| policy.requires_authenticated()) {
            crate::server::account_usage::refresh_for_routing().await;
        }
        if let Some(policy) = crate::server::turn_failover::best_fit_router::Policy::load()
            && policy.requires_authenticated()
        {
            let catalog = self.provider.model_routes();
            let source = catalog.iter().find(|route| {
                route.model == self.provider.model()
                    && self
                        .session_route_api_method()
                        .is_none_or(|method| method == route.api_method)
            });
            let routes = policy.candidate_routes(source, &catalog);
            let current = routes.iter().any(|route| {
                route.model == self.provider.model()
                    && self
                        .session_route_api_method()
                        .is_none_or(|method| method == route.api_method)
            });
            if !current {
                anyhow::ensure!(
                    !self.user_selected_model()
                        && !std::env::var("JCODE_MODEL_PINNED")
                            .is_ok_and(|value| !value.trim().is_empty()),
                    "Selected route is not an authenticated account with remaining quota"
                );
                let route = routes.first().ok_or_else(|| {
                    anyhow::anyhow!("No authenticated account has verified remaining quota")
                })?;
                self.set_model_from_startup_routing(
                    &crate::provider::RouteSelection::from_model_route(route).routed_model_spec(),
                )?;
            }
        }
        self.session.ensure_active_directive()?;
        self.registry
            .compaction()
            .write()
            .await
            .set_active_directive(self.session.active_directive.as_ref(), &self.session.id)?;
        let commands = crate::hooks::hook_commands("startup_context");
        if commands.is_empty() || self.cached_startup_context(&commands).is_some() {
            return Ok(());
        }
        let mut event = crate::hooks::HookEvent::new("startup_context")
            .session_id(&self.session.id)
            .field("SOURCE", self.startup_context_source)
            .field("MODEL", self.provider.model())
            .field(
                "AVAILABLE_EFFORTS",
                self.provider.available_efforts().join(","),
            );
        // The live catalog, so the control plane can route a NEW session from the
        // policy. `payload_json` drops this field first if the payload outgrows
        // its limit; the hook then simply routes nothing.
        if self.startup_context_source == "create" {
            let catalog = self.provider.model_routes();
            let policy = crate::server::turn_failover::best_fit_router::Policy::load();
            let routes = catalog
                .iter()
                .filter_map(|route| {
                    let policy = policy.as_ref().filter(|p| p.registry_approved(route))?;
                    let supported = match route.supported_effort_levels(self.provider.as_ref()) {
                        Ok(levels) => levels,
                        Err(error) => {
                            crate::logging::debug(&format!(
                                "Startup route effort unavailable: {error}"
                            ));
                            return None;
                        }
                    };
                    let supported = policy.startup_effort_levels(supported)?;
                    let mut value = match serde_json::to_value(route) {
                        Ok(value) => value,
                        Err(error) => {
                            crate::logging::warn(&format!(
                                "Could not encode startup route: {error}"
                            ));
                            return None;
                        }
                    };
                    value["supported_effort_levels"] = serde_json::json!(supported);
                    value["registry_approved"] = serde_json::json!(true);
                    Some(value)
                })
                .collect::<Vec<_>>();
            event = event.field("MODEL_ROUTES", serde_json::to_string(&routes)?);
        }
        event.cwd = self.session.working_dir.clone();
        let (context, routing) = crate::hooks::run_startup_context(&event, &commands).await?;
        self.apply_startup_routing(routing)?;
        let previous = self
            .session
            .startup_context
            .replace(crate::session::StoredStartupContext {
                session_id: self.session.id.clone(),
                cwd: self.session.working_dir.clone(),
                commands,
                context,
            });
        if let Err(error) = self.session.save() {
            self.session.startup_context = previous;
            return Err(error.context("startup_context persistence"));
        }
        Ok(())
    }

    /// Start a NEW session on the policy route, validated against the authenticated
    /// catalog and selected provider's effort ladder. Never on
    /// resume, never over a model the operator picked in-session, and never over
    /// an explicit per-invocation pin (`--model` sets `JCODE_MODEL_PINNED`).
    fn apply_startup_routing(
        &mut self,
        routing: crate::hooks::StartupRouting,
    ) -> anyhow::Result<()> {
        if self.startup_context_source != "create" {
            return Ok(());
        }

        // Context-only hooks do not override the existing startup selection.
        if routing.model.is_none() && routing.effort.is_none() {
            return Ok(());
        }

        let model = routing
            .model
            .ok_or_else(|| anyhow::anyhow!("startup routing requires a model"))?;
        let effort = routing
            .effort
            .map(|effort| effort.trim().to_ascii_lowercase());
        let model_pinned = self.user_selected_model()
            || std::env::var("JCODE_MODEL_PINNED").is_ok_and(|m| !m.trim().is_empty());

        let mut selected_route = None;
        let supported = if model_pinned {
            self.provider
                .available_efforts()
                .into_iter()
                .map(str::to_owned)
                .collect()
        } else {
            let policy = crate::server::turn_failover::best_fit_router::Policy::load()
                .ok_or_else(|| anyhow::anyhow!("missing or invalid routing policy"))?;
            let routes = self.provider.model_routes();
            let candidates = policy.candidate_routes(None, &routes);
            let route = candidates
                .iter()
                .find(|route| route.model == model)
                .ok_or_else(|| {
                    anyhow::anyhow!("startup routing model is not registry approved: {model}")
                })?;
            selected_route =
                Some(crate::provider::RouteSelection::from_model_route(route).routed_model_spec());
            route.supported_effort_levels(self.provider.as_ref())?
        };
        anyhow::ensure!(
            match effort.as_ref() {
                Some(effort) => supported.contains(effort),
                None => supported.is_empty(),
            },
            "startup routing effort is incompatible with target capabilities"
        );

        if let Some(route) = selected_route {
            self.set_model_from_startup_routing(&route)?;
            logging::info(&format!("startup routing: model -> {model}"));
        }

        if let Some(effort) = effort {
            self.set_validated_reasoning_effort(&effort)?;
            logging::info(&format!("startup routing: effort -> {effort}"));
        }
        Ok(())
    }

    fn append_startup_context(&self, prompt: &mut String) {
        let commands = crate::hooks::hook_commands("startup_context");
        if let Some(cached) = self.cached_startup_context(&commands)
            && !cached.context.is_empty()
        {
            prompt.push_str("\n\n");
            prompt.push_str(&cached.context);
        }
    }

    pub(crate) fn runtime_skills_snapshot(&self) -> serde_json::Value {
        let registry = self.current_skills_snapshot();
        let mut loaded = registry.list();
        loaded.sort_by(|a, b| a.name.cmp(&b.name));
        let skills: Vec<_> = loaded
            .iter()
            .map(|skill| {
                serde_json::json!({
                    "name": skill.name, "description": skill.description,
                    "path": skill.path, "allowed_tools": skill.allowed_tools,
                })
            })
            .collect();
        let endorsed: Vec<_> = crate::skill::endorsed_skills().iter().map(|skill| serde_json::json!({
            "name": skill.name, "description": skill.description, "category": skill.category,
            "source": skill.source, "install": skill.install, "installed": registry.contains(skill.name),
        })).collect();
        serde_json::json!({"skills": skills, "endorsed": endorsed, "active_skill": self.active_skill})
    }

    pub(crate) fn runtime_agent_model_overrides(&self) -> serde_json::Value {
        serde_json::json!(self.session.agent_model_overrides)
    }

    pub(crate) async fn runtime_context_snapshot(&self) -> serde_json::Value {
        let mut context = self.debug_context().await;
        context["messages"] = serde_json::json!(self.session.visible_conversation_messages());
        context["context_window"] = serde_json::json!(self.provider_context_window());
        context
    }

    /// Explicitly prepare/freeze the same tool surface used by provider turns.
    /// Unlike `debug_context`, this may update the tool cache. It never calls a provider.
    pub async fn prepare_debug_context(&mut self) -> serde_json::Value {
        let prepared_tools = self.tool_definitions().await;
        let mut context = self.debug_context().await;
        context["prepared_tools"] = serde_json::json!(prepared_tools);
        context
    }

    /// Inspect the next request's static context without inference, prewarming,
    /// or locking a new tool snapshot. Pending memory is deliberately not consumed.
    pub async fn debug_context(&self) -> serde_json::Value {
        let prompt = self.build_system_prompt_split(None);
        let current_tools = self.tool_definitions_for_debug().await;
        let effective_tools = self.locked_tools.as_ref().unwrap_or(&current_tools);
        let locked_tool_names = self.locked_tools.as_ref().map(|tools| {
            tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>()
        });
        serde_json::json!({
            "session_id": self.session.id,
            "working_dir": self.session.working_dir,
            "mode": if self.is_desktop_selfdev() { "desktop" }
                else if self.session.is_canary { "cli" } else { "regular" },
            "is_canary": self.session.is_canary,
            "system_prompt": {
                "static": prompt.static_part,
                "dynamic": prompt.dynamic_part,
                "pending_memory_included": false,
            },
            "tools_locked": self.locked_tools.is_some(),
            "locked_tool_names": locked_tool_names,
            "effective_tools": effective_tools,
            "current_tools": current_tools,
        })
    }

    pub(super) fn log_prompt_prefix_accounting(
        &self,
        split: &crate::prompt::SplitSystemPrompt,
        tools: &[ToolDefinition],
    ) {
        let system_tokens = split.estimated_tokens();
        let tool_tokens = ToolDefinition::aggregate_prompt_token_estimate(tools);
        let prefix_tokens = system_tokens + tool_tokens;
        logging::info(&format!(
            "Prompt prefix estimate: total={} tokens (system={} tools={})",
            prefix_tokens, system_tokens, tool_tokens
        ));
        // Static across rounds, so the next round's headroom decision uses this measurement.
        if let Ok(mut manager) = self.registry.compaction().try_write() {
            manager.set_static_prefix_tokens(prefix_tokens);
        }
    }

    pub(super) fn build_memory_prompt_nonblocking_shared(
        &self,
        messages: std::sync::Arc<[Message]>,
        _memory_event_tx: Option<crate::memory::MemoryEventSink>,
    ) -> Option<crate::memory::PendingMemory> {
        if !self.memory_enabled {
            return None;
        }

        let session_id = &self.session.id;

        let fresh_user_turn = crate::message::ends_with_fresh_user_turn(&messages);
        let pending = if fresh_user_turn {
            crate::memory::take_pending_memory_for_project(
                session_id,
                self.session.working_dir.as_deref(),
            )
        } else {
            None
        };

        // Use the persistent memory-agent pipeline as the single source of truth.
        // Running both this and the legacy MemoryManager background retrieval path
        // can prepare overlapping pending prompts for the same turn, which makes
        // memory injection feel overly aggressive.
        // Relevance results are consumed only at the start of a fresh user turn.
        // Enqueuing again after every tool result runs the local embedding model
        // for each provider continuation without creating an additional injection
        // opportunity. One update per user turn keeps memory current while avoiding
        // redundant 512-token inference during tool-heavy agent loops.
        if fresh_user_turn {
            crate::memory_agent::update_context_sync_with_dir(
                session_id,
                messages,
                self.session.working_dir.clone(),
            );
        }

        pending
    }

    /// Build split system prompt for better caching
    /// Returns static (cacheable) and dynamic (not cached) parts separately
    pub(super) fn build_system_prompt_split(
        &self,
        memory_prompt: Option<&str>,
    ) -> crate::prompt::SplitSystemPrompt {
        if let Some(ref override_prompt) = self.session.system_prompt {
            let mut static_part = override_prompt.clone();
            self.append_startup_context(&mut static_part);
            return crate::prompt::SplitSystemPrompt {
                static_part,
                dynamic_part: String::new(),
            };
        }

        // The active skill prompt is announced once in the transcript when the
        // skill is activated (see `announce_active_skill`). Keeping it out of
        // the system prompt means switching skills never invalidates the cache.
        let skill_prompt: Option<String> = None;

        // Frozen per session so skill installs never rewrite the cached
        // system prefix. Later installs are announced in the transcript.
        let available_skills = &self.prompt_skills_snapshot;

        let working_dir = self
            .session
            .working_dir
            .as_ref()
            .map(std::path::PathBuf::from);

        let (mut split, _context_info) = crate::prompt::build_system_prompt_split_with_agents_md(
            skill_prompt.as_deref(),
            available_skills,
            self.session.is_canary,
            memory_prompt,
            working_dir.as_deref(),
            self.agents_md_snapshot.clone(),
        );

        self.append_startup_context(&mut split.static_part);
        split
    }

    /// Non-blocking memory prompt - takes pending result and spawns check for next turn
    #[cfg(test)]
    pub(super) fn build_memory_prompt_nonblocking(
        &self,
        messages: &[Message],
        _memory_event_tx: Option<crate::memory::MemoryEventSink>,
    ) -> Option<crate::memory::PendingMemory> {
        self.build_memory_prompt_nonblocking_shared(messages.to_vec().into(), _memory_event_tx)
    }
}

#[cfg(test)]
mod tests {
    use crate::agent::effort_route_tests::{LadderProvider, agent_with};
    use crate::provider::Provider;
    use std::sync::Arc;

    #[tokio::test]
    async fn startup_routing_applies_effort_without_overriding_user_pin() {
        let provider = Arc::new(LadderProvider::new(vec!["low", "high"], Some("low")));
        let mut agent = agent_with(provider.clone()).await;
        agent.startup_context_source = "create".into();
        agent
            .provider_runtime_state
            .apply(crate::provider::ProviderStateEvent::selected_model(
                crate::provider::ProviderModelSelectionSource::User,
                provider.model(),
            ));
        let generation = agent.provider_model_selection_generation();
        assert!(agent.user_selected_model());
        agent
            .apply_startup_routing(crate::hooks::StartupRouting {
                model: Some("policy-model".into()),
                effort: Some("high".into()),
            })
            .unwrap();
        assert_eq!(agent.provider.model(), "ladder-model");
        assert_eq!(agent.provider_model_selection_generation(), generation);
        assert_eq!(agent.provider.reasoning_effort().as_deref(), Some("high"));
    }

    #[tokio::test]
    async fn startup_routing_rejects_unauthenticated_catalog_selection() {
        for model in ["missing-model", "unavailable-model"] {
            let provider = Arc::new(LadderProvider::new(vec!["low", "high"], Some("low")));
            let mut agent = agent_with(provider).await;
            agent.startup_context_source = "create".into();
            let result = agent.apply_startup_routing(crate::hooks::StartupRouting {
                model: Some(model.into()),
                effort: Some("high".into()),
            });
            assert!(result.is_err(), "accepted unavailable route {model}");
            assert_eq!(agent.provider.model(), "ladder-model");
            assert_eq!(agent.provider.reasoning_effort().as_deref(), Some("low"));
        }
    }

    include!("prompting_tests.rs");

    #[tokio::test]
    async fn startup_routing_rejects_incomplete_route_before_mutation() {
        for routing in [
            crate::hooks::StartupRouting {
                model: Some("policy-model".into()),
                effort: None,
            },
            crate::hooks::StartupRouting {
                model: None,
                effort: Some("high".into()),
            },
        ] {
            let provider = Arc::new(LadderProvider::new(vec!["low", "high"], Some("low")));
            let mut agent = agent_with(provider).await;
            agent.startup_context_source = "create".into();
            assert!(agent.apply_startup_routing(routing).is_err());
            assert_eq!(agent.provider.model(), "ladder-model");
            assert_eq!(agent.provider.reasoning_effort().as_deref(), Some("low"));
        }
    }

    #[tokio::test]
    async fn startup_routing_rejects_unsupported_effort_before_model_mutation() {
        for effort in ["none", "minimal", "low", "medium", "unsupported"] {
            let provider = Arc::new(LadderProvider::new(vec!["high"], Some("low")));
            let mut agent = agent_with(provider).await;
            agent.startup_context_source = "create".into();
            let generation = agent.provider_model_selection_generation();
            let model = agent.session.model.clone();
            let result = agent.apply_startup_routing(crate::hooks::StartupRouting {
                model: Some("policy-model".into()),
                effort: Some(effort.into()),
            });
            assert!(result.is_err(), "accepted startup effort {effort}");
            assert_eq!(agent.provider.model(), "ladder-model");
            assert_eq!(agent.session.model, model);
            assert_eq!(agent.provider_model_selection_generation(), generation);
            assert_eq!(agent.provider.reasoning_effort().as_deref(), Some("low"));
            assert!(agent.session.startup_context.is_none());
        }
    }

    #[tokio::test]
    async fn startup_routing_rejects_invalid_effort() {
        let provider = Arc::new(LadderProvider::new(vec!["low", "high"], Some("low")));
        let mut agent = agent_with(provider).await;
        agent.startup_context_source = "create".into();
        let result = agent.apply_startup_routing(crate::hooks::StartupRouting {
            model: Some("ladder-model".into()),
            effort: Some("unsupported".into()),
        });
        assert!(result.is_err());
        assert_eq!(agent.provider.reasoning_effort().as_deref(), Some("low"));
        assert!(agent.session.startup_context.is_none());
    }

    #[tokio::test]
    async fn startup_routing_preserves_resumed_session_effort() {
        let provider = Arc::new(LadderProvider::new(vec!["low", "high"], Some("low")));
        let mut agent = agent_with(provider).await;
        agent.startup_context_source = "resume".into();
        agent
            .apply_startup_routing(crate::hooks::StartupRouting {
                model: None,
                effort: Some("high".into()),
            })
            .unwrap();
        assert_eq!(agent.provider.reasoning_effort().as_deref(), Some("low"));
    }
}
