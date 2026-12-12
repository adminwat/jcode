use super::*;

impl App {
    /// The model routes to consider when computing an error fallback, working in
    /// both local and remote sessions. Never infer routes from bare model IDs.
    pub(super) fn fallback_candidate_routes(&self) -> Vec<crate::provider::ModelRoute> {
        self.qualified_fallback_routes()
            .into_iter()
            .map(|(route, _)| route)
            .collect()
    }

    fn qualified_fallback_routes(&self) -> Vec<(crate::provider::ModelRoute, Option<String>)> {
        let (routes, provider, effort) = if self.is_remote {
            (
                self.remote_model_options.clone(),
                None,
                self.remote_reasoning_effort_hint(),
            )
        } else {
            (
                self.provider.model_routes(),
                Some(self.provider.as_ref()),
                self.provider.reasoning_effort(),
            )
        };
        jcode_app_core::server::qualify_failover_routes(routes, provider, effort.as_deref())
    }

    pub(super) fn qualified_fallback_target(
        &self,
        spec: &str,
    ) -> Option<(crate::provider::RouteSelection, Option<String>)> {
        self.qualified_fallback_routes()
            .into_iter()
            .find_map(|(route, effort)| {
                let selection = crate::provider::RouteSelection::from_model_route(&route);
                (selection.routed_model_spec() == spec).then_some((selection, effort))
            })
    }

    pub(super) fn apply_qualified_local_fallback(
        &mut self,
        selection: &crate::provider::RouteSelection,
        effort: Option<String>,
    ) -> anyhow::Result<()> {
        self.provider.set_route_selection(selection)?;
        if let Some(effort) = effort.as_deref() {
            self.provider.set_reasoning_effort(effort)?;
        }
        self.session.reasoning_effort = self.provider.reasoning_effort();
        self.session.route_api_method = Some(selection.api_method.clone());
        Ok(())
    }

    /// The api_method string of the route currently in use, used to exclude the
    /// failed route and to recognize same-model/different-method alternatives.
    pub(in crate::tui::app) fn current_route_api_method(&self) -> Option<String> {
        // Session route metadata records a past selection, not necessarily the
        // credential now in use (e.g. after /account or a remote route switch).
        // Prefer the same authoritative credential that drives billing identity
        // so we never offer the active route as its own fallback.
        let provider =
            jcode_provider_core::parse_provider_hint(&self.current_provider_label_for_fallback());
        let credential = if self.is_remote {
            self.remote_resolved_credential
        } else {
            self.provider.active_resolved_credential()
        };
        use jcode_provider_core::{ActiveProvider, ResolvedCredential};
        let account_method = |base: &str| {
            if !self.is_remote
                && let Some(label) = self.provider.oauth_account_label()
            {
                return format!("{base}@{label}");
            }
            if let Some(method) = self.session.route_api_method.as_deref()
                && method
                    .split_once('@')
                    .is_some_and(|(prefix, _)| prefix == base)
                && jcode_provider_core::oauth_account_label(method).is_some()
            {
                return method.to_string();
            }
            let label = if self.is_remote {
                None
            } else if base == "claude-oauth" {
                crate::auth::claude::active_account_label()
            } else {
                crate::auth::codex::active_account_label()
            };
            label
                .map(|label| format!("{base}@{label}"))
                .unwrap_or_else(|| base.to_string())
        };
        match (provider, credential) {
            (Some(ActiveProvider::Claude), Some(ResolvedCredential::Oauth)) => {
                Some(account_method("claude-oauth"))
            }
            (Some(ActiveProvider::Claude), Some(ResolvedCredential::ApiKey)) => {
                Some("claude-api".to_string())
            }
            (Some(ActiveProvider::OpenAI), Some(ResolvedCredential::Oauth)) => {
                Some(account_method("openai-oauth"))
            }
            (Some(ActiveProvider::OpenAI), Some(ResolvedCredential::ApiKey)) => {
                Some("openai-api".to_string())
            }
            _ => self.session.route_api_method.clone(),
        }
    }

    pub(super) fn current_provider_label_for_fallback(&self) -> String {
        if self.is_remote {
            self.remote_provider_name
                .clone()
                .unwrap_or_else(|| "remote".to_string())
        } else {
            self.provider.name().to_string()
        }
    }
}
