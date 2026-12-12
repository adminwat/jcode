use super::*;

fn authenticated_quota_headroom(
    authenticated: bool,
    windows: impl Iterator<Item = f64>,
) -> Option<f64> {
    if !authenticated {
        return None;
    }
    let mut minimum: Option<f64> = None;
    for remaining in windows {
        if !remaining.is_finite() || !(0.0..=1.0).contains(&remaining) || remaining == 0.0 {
            return None;
        }
        minimum = Some(minimum.map_or(remaining, |old| old.min(remaining)));
    }
    minimum
}

impl Policy {
    pub(crate) fn from_json(text: &str) -> Option<Self> {
        let raw: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => {
                crate::logging::warn(&format!("routing-policy.json invalid: {e}"));
                return None;
            }
        };
        raw.get("tiers")?.as_object()?;
        let mut models = HashMap::new();
        for value in raw.get("models")?.as_array()? {
            let policy: ModelCapabilityPolicy = match serde_json::from_value(value.clone()) {
                Ok(policy) => policy,
                Err(error) => {
                    crate::logging::warn(&format!("Invalid routing registry metadata: {error}"));
                    return None;
                }
            };
            if [&policy.provider, &policy.model, &policy.purpose]
                .iter()
                .any(|s| s.trim().is_empty())
                || policy.context_window == 0
                || policy
                    .supported_effort_levels
                    .iter()
                    .any(|effort| effort.trim().is_empty())
                || [&policy.capabilities, &policy.task_profiles]
                    .iter()
                    .any(|items| items.is_empty() || items.iter().any(|s| s.trim().is_empty()))
            {
                return None;
            }
            let key = (policy.provider.clone(), policy.model.clone());
            if models.insert(key, policy).is_some() {
                return None;
            }
        }
        Some(Self {
            raw,
            models,
            authenticated_accounts: Vec::new(),
        })
    }

    /// Re-read on each call: the file is small and edits must apply without a restart.
    pub(crate) fn load() -> Option<Self> {
        match std::fs::read_to_string(policy_path()?) {
            Ok(text) => Self::from_json(&text)
                .filter(|policy| {
                    policy
                        .raw
                        .pointer("/invariants/dynamic_model_registry/require_registry_approved")
                        .and_then(Value::as_bool)
                        == Some(true)
                        && policy
                            .raw
                            .pointer(
                                "/phases/startup_effort_normalization/require_registry_approved",
                            )
                            .and_then(Value::as_bool)
                            == Some(true)
                        && policy.picker_startup_contract().is_ok()
                        && policy.reconciliation_event().is_ok()
                })
                .map(|mut policy| {
                    use crate::auth::account_pool;
                    policy.authenticated_accounts = account_pool::oauth_logins()
                        .into_iter()
                        .filter_map(|login| {
                            let key = account_pool::account_key(login.provider, Some(&login.label));
                            Some(AuthenticatedAccount {
                                method: account_pool::default_route_for_key(&key)?.to_string(),
                                #[cfg(test)]
                                plan: account_pool::subscription_label(&key)
                                    .unwrap_or_else(String::new),
                                headroom: {
                                    let windows =
                                        account_remaining_quota(login.provider, Some(&login.label));
                                    if windows.values().any(|value| {
                                        !value.is_finite() || !(0.0..=1.0).contains(value)
                                    }) {
                                        Some(f64::NAN)
                                    } else {
                                        windows.values().copied().reduce(f64::min)
                                    }
                                },
                                label: login.label,
                                active: login.active,
                            })
                        })
                        .collect();
                    let status = crate::auth::AuthStatus::check_fast_nonblocking();
                    for descriptor in crate::provider_catalog::login_providers() {
                        if status.state_for_provider(*descriptor)
                            != crate::auth::AuthState::Available
                        {
                            continue;
                        }
                        let Some(method) = account_pool::default_route_for_key(descriptor.id)
                        else {
                            continue;
                        };
                        let method = match descriptor.target {
                            crate::provider_catalog::LoginProviderTarget::OpenAiCompatible(
                                profile,
                            ) => {
                                format!("openai-compatible:{}", profile.id)
                            }
                            _ => method.to_string(),
                        };
                        if policy
                            .authenticated_accounts
                            .iter()
                            .any(|account| account.method == method)
                        {
                            continue;
                        }
                        policy.authenticated_accounts.push(AuthenticatedAccount {
                            method: method.to_string(),
                            label: String::new(),
                            active: true,
                            #[cfg(test)]
                            plan: String::new(),
                            headroom: None,
                        });
                    }
                    policy
                }),
            Err(_) => None,
        }
    }

    pub(crate) fn reconciliation_event(&self) -> Result<&str, String> {
        let policy = self
            .raw
            .pointer("/phases/local_preferences")
            .ok_or("missing local preference policy")?;
        if policy.get("unapproved_primary").and_then(Value::as_str) != Some("registry_primary")
            || policy.get("unapproved_background").and_then(Value::as_str) != Some("clear")
        {
            return Err("invalid local preference policy".into());
        }
        policy
            .get("telemetry_event")
            .and_then(Value::as_str)
            .filter(|event| !event.trim().is_empty() && !event.chars().any(char::is_control))
            .ok_or_else(|| "missing or invalid reconciliation telemetry event".into())
    }

    pub(crate) fn picker_startup_contract(&self) -> Result<(&str, String), String> {
        let phases = self.raw.get("phases").ok_or("missing routing phases")?;
        let phase = phases
            .get("startup_phase")
            .and_then(Value::as_str)
            .ok_or("missing startup phase")?;
        let effort = self
            .phase_effort(phase)
            .ok_or("missing or invalid startup effort policy")?;
        let tiers = self
            .raw
            .get("tiers")
            .and_then(Value::as_object)
            .ok_or("missing routing tiers")?;
        let mut parents = tiers.iter().filter(|(_, tier)| {
            tier.get("use_for")
                .and_then(Value::as_array)
                .is_some_and(|uses| uses.iter().any(|v| v.as_str() == Some("parent")))
        });
        let (tier, _) = parents.next().ok_or("missing parent routing tier")?;
        if parents.next().is_some() {
            return Err("ambiguous parent routing tiers".into());
        }
        Ok((tier.as_str(), effort))
    }

    pub(super) fn class_has(&self, class: &str, key: &str, hay: &str) -> bool {
        strs(&self.raw, &format!("/billing/classify/{class}/{key}"))
            .iter()
            .any(|needle| hay.contains(needle.as_str()))
    }

    pub(crate) fn classify(&self, route: &ModelRoute, approved: &HashSet<String>) -> Billing {
        let api = route.api_method.to_lowercase();
        let detail = route.detail.to_lowercase();
        let kind = route.cheapness.as_ref().map(|c| match c.billing_kind {
            RouteBillingKind::Metered => "metered",
            RouteBillingKind::Subscription => "subscription",
            RouteBillingKind::IncludedQuota => "included_quota",
            RouteBillingKind::Unknown => "unknown",
        });
        let kind_is = |class: &str| {
            kind.is_some_and(|k| {
                strs(
                    &self.raw,
                    &format!("/billing/classify/{class}/billing_kind"),
                )
                .iter()
                .any(|x| x == k)
            })
        };
        if self.class_has("browser", "api_method_contains", &api) {
            return Billing::Browser;
        }
        if self.class_has("oauth", "api_method_contains", &api) {
            return Billing::Oauth;
        }
        if self.is_true_local(route) || self.class_has("local", "detail_contains", &detail) {
            return Billing::Local;
        }
        if kind_is("subscription") {
            return Billing::Subscription;
        }
        // An operator approval in provider config outranks the metered/unknown default.
        if approved
            .iter()
            .any(|p| api.ends_with(&format!(":{p}")) || api == *p)
        {
            return Billing::MeteredApproved;
        }
        if kind_is("metered") {
            return Billing::Metered;
        }
        Billing::Unknown
    }

    /// Loopback host in the route detail AND no remote/cloud/proxy marker anywhere.
    pub(crate) fn is_true_local(&self, route: &ModelRoute) -> bool {
        let detail = route.detail.to_lowercase();
        let all = format!("{} {} {}", route.model, route.api_method, route.detail).to_lowercase();
        strs(&self.raw, "/local_detection/loopback_hosts")
            .iter()
            .any(|h| detail.contains(&format!("//{h}")))
            && !strs(&self.raw, "/local_detection/remote_markers")
                .iter()
                .any(|m| all.contains(m.as_str()))
    }

    pub(super) fn num(&self, ptr: &str) -> Option<u64> {
        self.raw.pointer(ptr).and_then(Value::as_u64)
    }

    /// Policy-bound picker freshness; absent bounds disable automatic refresh.
    pub fn picker_refresh_ttl(&self) -> Option<Duration> {
        self.num("/invariants/catalog/picker_refresh_ttl_s")
            .filter(|s| *s > 0)
            .map(Duration::from_secs)
    }

    /// Spawn prompt -> tier.
    pub(crate) fn classify_spawn(&self, prompt: &str) -> &str {
        self.classify_spawn_detail(prompt).tier
    }

    /// Spawn prompt -> tier plus telemetry facts. A read-only marker
    /// ("do not edit", "read-only") wins, then a whole-word mutating marker,
    /// else read-only by file count. Read-only never yields `code_execution`.
    pub(crate) fn classify_spawn_detail(&self, prompt: &str) -> SpawnClass<'_> {
        let p = prompt.to_lowercase();
        let tier = |k: &str| {
            self.raw
                .pointer(&format!("/swarm_classification/{k}"))
                .and_then(Value::as_str)
                .filter(|name| self.tier(name).is_some())
                .unwrap_or("")
        };
        let re = match self
            .raw
            .pointer("/swarm_classification/file_token_regex")
            .and_then(Value::as_str)
            .map(regex::Regex::new)
        {
            Some(Ok(re)) => Some(re),
            Some(Err(e)) => {
                crate::logging::warn(&format!("routing-policy file_token_regex invalid: {e}"));
                None
            }
            None => None,
        };
        let mut files: Vec<String> = match &re {
            Some(re) => re.find_iter(&p).map(|m| m.as_str().to_string()).collect(),
            None => Vec::new(),
        };
        files.sort();
        files.dedup();
        let mut ro = strs(&self.raw, "/swarm_classification/read_only_markers");
        if ro.is_empty() {
            ro = DEFAULT_READ_ONLY_MARKERS
                .iter()
                .map(|s| s.to_string())
                .collect();
        }
        let read_only = ro.iter().find(|m| p.contains(m.as_str()));
        let mutating = match read_only {
            Some(_) => None,
            None => strs(&self.raw, "/swarm_classification/mutating_markers")
                .into_iter()
                .find(|m| has_word(&p, m)),
        };
        if let Some(m) = mutating {
            return SpawnClass {
                tier: tier("mutating_tier"),
                mutating: true,
                reason: format!("mutating_marker:{m}"),
                files,
            };
        }
        let small = self
            .num("/swarm_classification/small_max_files")
            .unwrap_or(3) as usize;
        let why = read_only.map_or("no_mutating_marker".to_string(), |m| {
            format!("read_only_marker:{m}")
        });
        let (t, reason) = if !files.is_empty() && files.len() <= small {
            (
                tier("small_read_only_tier"),
                format!("{why};files<={small}"),
            )
        } else {
            (
                tier("read_only_tier"),
                format!("{why};files={}", files.len()),
            )
        };
        SpawnClass {
            tier: t,
            mutating: false,
            reason,
            files,
        }
    }

    /// Rough token estimate for payload-aware context escalation.
    pub(crate) fn estimate_tokens(&self, text: &str) -> u64 {
        let cpt = self
            .num("/invariants/context_escalation/chars_per_token")
            .unwrap_or(4)
            .max(1);
        text.len() as u64 / cpt
    }

    pub(super) fn escalation(&self) -> f64 {
        self.raw
            .pointer("/invariants/context_escalation/multiplier")
            .and_then(Value::as_f64)
            .unwrap_or(1.5)
    }

    pub(crate) fn tier_names(&self) -> impl Iterator<Item = &str> {
        self.raw["tiers"]
            .as_object()
            .into_iter()
            .flat_map(|tiers| tiers.keys().map(String::as_str))
    }

    pub(crate) fn spill_to(&self, tier: &str) -> Option<&str> {
        let want = self.tier(tier)?.get("spill_to")?.as_str()?;
        self.tier(want).map(|_| want)
    }

    pub(crate) fn allowed(&self, b: Billing) -> bool {
        let allow = strs(&self.raw, "/billing/allow");
        allow.iter().any(|a| a == b.as_str())
            || (b == Billing::MeteredApproved
                && self
                    .raw
                    .pointer("/billing/allow_metered_when")
                    .and_then(Value::as_str)
                    == Some("metered_approved"))
    }

    pub(super) fn tier(&self, tier: &str) -> Option<&Value> {
        self.raw.pointer(&format!("/tiers/{tier}"))
    }

    pub(crate) fn context_window(&self, route: &ModelRoute) -> Option<u64> {
        if let Some(policy) = self
            .models
            .get(&(route.provider.clone(), route.model.clone()))
        {
            return Some(policy.context_window);
        }
        None
    }

    pub(crate) fn preserves_requirements(&self, source: &ModelRoute, target: &ModelRoute) -> bool {
        let Some(source) = self
            .models
            .get(&(source.provider.clone(), source.model.clone()))
        else {
            return false;
        };
        self.models
            .get(&(target.provider.clone(), target.model.clone()))
            .is_some_and(|target| {
                target.context_window >= source.context_window
                    && source
                        .capabilities
                        .iter()
                        .all(|item| target.capabilities.contains(item))
                    && source
                        .task_profiles
                        .iter()
                        .all(|item| target.task_profiles.contains(item))
            })
    }

    pub(crate) fn failover_routes(
        &self,
        source: &ModelRoute,
        routes: &[ModelRoute],
    ) -> Vec<ModelRoute> {
        self.candidate_routes(Some(source), routes)
    }

    pub(crate) fn candidate_routes(
        &self,
        source: Option<&ModelRoute>,
        routes: &[ModelRoute],
    ) -> Vec<ModelRoute> {
        self.candidate_route_refs(source, routes)
            .into_iter()
            .cloned()
            .collect()
    }

    fn candidate_route_refs<'a>(
        &self,
        source: Option<&ModelRoute>,
        routes: &'a [ModelRoute],
    ) -> Vec<&'a ModelRoute> {
        let mut routes: Vec<_> = routes
            .iter()
            .filter(|route| {
                source.is_none_or(|source| self.preserves_requirements(source, route))
                    && self.registry_approved(route)
            })
            .collect();
        routes.sort_by(|a, b| self.compare_routes(a, b));
        routes
    }

    pub(crate) fn compare_routes(&self, a: &ModelRoute, b: &ModelRoute) -> std::cmp::Ordering {
        let score = |route: &ModelRoute| {
            let weight = |name: &str| {
                self.raw
                    .pointer(&format!(
                        "/invariants/dynamic_model_registry/ranking_weights/{name}"
                    ))
                    .and_then(Value::as_f64)
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .unwrap_or(0.0)
            };
            weight("quota_headroom") * self.paid_headroom(route).unwrap_or(0.0)
                + weight("context_window") * self.context_window(route).unwrap_or(0) as f64
                - weight("reference_cost")
                    * route
                        .cheapness
                        .as_ref()
                        .and_then(|cost| cost.estimated_reference_cost_micros)
                        .unwrap_or(0) as f64
        };
        score(b)
            .total_cmp(&score(a))
            .then_with(|| a.api_method.cmp(&b.api_method))
            .then_with(|| a.model.cmp(&b.model))
    }

    pub(crate) fn registry_approved(&self, route: &ModelRoute) -> bool {
        route.available
            && (!self.requires_authenticated() || self.paid_headroom(route).is_some())
            && self
                .models
                .get(&(route.provider.clone(), route.model.clone()))
                .is_some_and(|metadata| metadata.approved && !metadata.deprecated)
    }

    pub(crate) fn startup_effort_levels(&self, mut supported: Vec<String>) -> Option<Vec<String>> {
        let had_tiers = !supported.is_empty();
        let ladder = self.effort_ladder();
        supported.retain(|effort| ladder.contains(effort));
        (!had_tiers || !supported.is_empty()).then_some(supported)
    }

    // Outer None rejects the route. Inner None means the target has no effort tiers.
    pub(crate) fn failover_effort(
        &self,
        route: &ModelRoute,
        runtime: Option<&dyn crate::provider::Provider>,
        current: Option<&str>,
    ) -> Option<Option<String>> {
        if !self.registry_approved(route) || route.api_method.trim().is_empty() {
            return None;
        }
        let registered = &self
            .models
            .get(&(route.provider.clone(), route.model.clone()))?
            .supported_effort_levels;
        let supported = match runtime {
            Some(provider) => match route.supported_effort_levels(provider) {
                Ok(levels) => levels,
                Err(error) => {
                    crate::logging::debug(&format!("Failover route effort unavailable: {error}"));
                    return None;
                }
            },
            None => registered.clone(),
        };
        if supported.is_empty() && registered.is_empty() {
            return Some(None);
        }
        let ladder = self.effort_ladder();
        let rank = |effort: &str| ladder.iter().position(|item| item == effort);
        let ceiling = rank(self.raw.pointer("/phases/max_effort")?.as_str()?)?;
        let desired = current.and_then(rank).or_else(|| {
            self.phase_effort(&self.classify_phase(""))
                .as_deref()
                .and_then(rank)
        })?;
        ladder[..=desired.min(ceiling)]
            .iter()
            .rev()
            .find(|effort| supported.contains(effort) && registered.contains(effort))
            .cloned()
            .map(Some)
    }

    pub(crate) fn requires_authenticated(&self) -> bool {
        self.raw
            .pointer("/invariants/dynamic_model_registry/require_authenticated")
            .and_then(Value::as_bool)
            == Some(true)
    }

    pub(crate) fn authenticated_headroom(&self, route: &ModelRoute) -> Option<f64> {
        let (base, label) = route
            .api_method
            .split_once('@')
            .map_or((route.api_method.as_str(), None), |(base, label)| {
                (base, Some(label))
            });
        let matches: Vec<_> = self
            .authenticated_accounts
            .iter()
            .filter(|account| {
                jcode_provider_core::ModelRouteApiMethod::parse(base)
                    == jcode_provider_core::ModelRouteApiMethod::parse(&account.method)
                    && label.map_or(account.active, |label| label == account.label)
            })
            .collect();
        matches
            .into_iter()
            .filter_map(|account| match account.headroom {
                None => Some(0.0),
                Some(value) => authenticated_quota_headroom(true, [value].into_iter()),
            })
            .max_by(f64::total_cmp)
    }

    pub(crate) fn paid_headroom(&self, route: &ModelRoute) -> Option<f64> {
        self.authenticated_headroom(route)
    }

    pub(super) fn supports_tools(&self, route: &ModelRoute) -> bool {
        self.models
            .get(&(route.provider.clone(), route.model.clone()))
            .is_some_and(|metadata| {
                metadata
                    .capabilities
                    .iter()
                    .any(|capability| capability == "tools")
            })
    }

    /// Rank eligible routes for `tier`, best first. `probe` decides local warmth.
    pub(crate) fn rank<'a>(
        &self,
        tier: &str,
        routes: &'a [ModelRoute],
        approved: &HashSet<String>,
        requirements: (u64, &[String]),
        excluded: &HashSet<String>,
        probe: &dyn Fn(&ModelRoute) -> bool,
    ) -> Vec<(&'a ModelRoute, Billing)> {
        let Some(t) = self.tier(tier) else {
            return Vec::new();
        };
        let prefer = strs(t, "/prefer");
        let need_tools = t
            .get("supports_tools")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let (payload_tokens, required_capabilities) = requirements;
        let required_task_profile = t.get("task_profile").and_then(Value::as_str);
        let min_ctx = t
            .get("min_context_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        // Payload-aware escalation: window must be >= estimated tokens * multiplier.
        let need_ctx = min_ctx.max((payload_tokens as f64 * self.escalation()).ceil() as u64);
        self.candidate_route_refs(None, routes)
            .into_iter()
            .filter(|r| !excluded.contains(&route_id(r)))
            .map(|r| (r, self.classify(r, approved)))
            .filter(|(_, b)| {
                self.requires_authenticated()
                    || (self.allowed(*b) && prefer.iter().any(|p| p == b.as_str()))
            })
            .filter(|(r, _)| !need_tools || self.supports_tools(r))
            .filter(|(r, _)| self.context_window(r).is_some_and(|c| c >= need_ctx))
            .filter(|(r, _)| {
                if required_capabilities.is_empty() {
                    return true;
                }
                self.models
                    .get(&(r.provider.clone(), r.model.clone()))
                    .is_some_and(|p| {
                        required_capabilities
                            .iter()
                            .all(|c| p.capabilities.contains(c))
                    })
            })
            .filter(|(r, _)| {
                required_task_profile.is_none_or(|profile| {
                    self.models
                        .get(&(r.provider.clone(), r.model.clone()))
                        .is_some_and(|p| p.task_profiles.contains(&profile.to_string()))
                })
            })
            // A local route is only eligible while its endpoint answers within 2s.
            .filter(|(r, b)| *b != Billing::Local || probe(r))
            .collect()
    }

    pub(crate) fn step_down_on(&self) -> Vec<String> {
        strs(&self.raw, "/stickiness/step_down_on")
    }
}

#[cfg(test)]
mod paid_admission_tests {
    use super::authenticated_quota_headroom;

    #[test]
    fn paid_admission_requires_successful_nonempty_unexhausted_quota() {
        assert_eq!(authenticated_quota_headroom(false, [0.9].into_iter()), None);
        assert_eq!(authenticated_quota_headroom(true, [].into_iter()), None);
        for invalid in [0.0, -0.1, 1.1, f64::NAN, f64::INFINITY] {
            assert_eq!(
                authenticated_quota_headroom(true, [0.9, invalid].into_iter()),
                None
            );
        }
        assert_eq!(
            authenticated_quota_headroom(true, [0.8, 0.3].into_iter()),
            Some(0.3)
        );
    }
}
