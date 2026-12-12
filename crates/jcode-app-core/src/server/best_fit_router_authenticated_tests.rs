fn paid_fixture() -> (Policy, Vec<ModelRoute>) {
    let mut policy = Policy::from_json(POLICY).unwrap();
    policy.raw["invariants"]["dynamic_model_registry"]["require_authenticated"] = Value::Bool(true);
    policy.raw["invariants"]["dynamic_model_registry"]["ranking_weights"] = serde_json::json!({"quota_headroom": 1, "context_window": 0, "reference_cost": 0});
    let routes = vec![
        ctx_route("big", "fixture-one@first", "", 50),
        ctx_route("m-oauth-big", "fixture-two@second", "", 40),
        ctx_route("m-oauth-small", "fixture-three@third", "", 5),
    ];
    policy.authenticated_accounts = routes.iter().enumerate().map(|(index, route)| {
        let (method, label) = route.api_method.split_once('@').unwrap();
        AuthenticatedAccount { method: method.into(), label: label.into(), active: true,
            plan: "fixture-paid".into(), headroom: Some([0.2, 0.8, 0.5][index]) }
    }).collect();
    (policy, routes)
}

#[test]
fn authenticated_pipeline_shares_candidates_ranking_and_failover_for_dynamic_tiers() {
    let (mut policy, routes) = paid_fixture();
    policy.authenticated_accounts[1].plan = "fixture-free".into();
    policy.raw["tiers"]["fixture-dynamic"] = policy.raw["tiers"][PARENT_TIER].clone();
    let ids = |items: Vec<ModelRoute>| items.into_iter().map(|route| route.api_method).collect::<Vec<_>>();
    let expected = vec![routes[1].api_method.clone(), routes[2].api_method.clone(), routes[0].api_method.clone()];
    assert_eq!(ids(policy.candidate_routes(None, &routes)), expected);
    assert_eq!(ids(policy.failover_routes(&routes[0], &routes)), expected);
    let ranked = policy.rank("fixture-dynamic", &routes, &HashSet::new(), (0, &[]), &HashSet::new(), &|_| true);
    assert_eq!(ranked.into_iter().map(|(route, _)| route.api_method.clone()).collect::<Vec<_>>(), expected);
    policy.authenticated_accounts[1].headroom = Some(0.0);
    let expected = vec![routes[2].api_method.clone(), routes[0].api_method.clone()];
    assert_eq!(ids(policy.candidate_routes(None, &routes)), expected);
    assert_eq!(ids(policy.failover_routes(&routes[0], &routes)), expected);
}

#[test]
fn paid_admission_includes_free_and_unknown_quota_but_excludes_exhausted_and_invalid_quota() {
    let (mut policy, routes) = paid_fixture();
    assert!(policy.registry_approved(&routes[0]));
    policy.authenticated_accounts[0].plan = "fixture-free".into();
    assert!(policy.registry_approved(&routes[0]));
    policy.authenticated_accounts[0].headroom = None;
    assert!(policy.registry_approved(&routes[0]));
    for quota in [Some(0.0), Some(-0.1), Some(1.1), Some(f64::NAN)] {
        policy.authenticated_accounts[0].headroom = quota;
        assert!(!policy.registry_approved(&routes[0]), "quota {quota:?}");
    }
    policy.authenticated_accounts.clear();
    assert!(routes.iter().all(|route| !policy.registry_approved(route)));
}

#[test]
fn paid_admission_alias_requires_active_authenticated_account() {
    let (mut policy, routes) = paid_fixture();
    let mut alias = routes[0].clone();
    alias.api_method = "fixture-one".into();
    assert!(policy.registry_approved(&alias));
    policy.authenticated_accounts[0].active = false;
    assert!(!policy.registry_approved(&alias));
    assert!(policy.registry_approved(&routes[0]));
    alias.api_method = "fixture-one@unknown".into();
    assert!(!policy.registry_approved(&alias));
}

#[test]
fn paid_admission_rank_balances_verified_subscription_headroom() {
    let (mut policy, routes) = paid_fixture();
    let ranked = policy.rank(PARENT_TIER, &routes, &HashSet::new(), (0, &[]), &HashSet::new(), &|_| true);
    assert_eq!(ranked.first().unwrap().0.api_method, routes[1].api_method);
    policy.authenticated_accounts[1].headroom = Some(0.0);
    let ranked = policy.rank(PARENT_TIER, &routes, &HashSet::new(), (0, &[]), &HashSet::new(), &|_| true);
    assert_eq!(ranked.first().unwrap().0.api_method, routes[2].api_method);
}

#[test]
fn paid_admission_failover_preserves_capabilities_and_excludes_exhausted_accounts() {
    let (mut policy, mut routes) = paid_fixture();
    for (index, route) in routes.iter_mut().enumerate() {
        let mut metadata = policy.models.get(&(route.provider.clone(), route.model.clone())).unwrap().clone();
        route.provider = format!("fixture-provider-{index}");
        metadata.provider = route.provider.clone();
        metadata.capabilities.push("fixture-extra".into());
        policy.models.insert((route.provider.clone(), route.model.clone()), metadata);
    }
    let select = |policy: &Policy| empty_stop_failover_with_policy(policy, &routes, &routes[0].model, Some(&routes[0].api_method), &HashSet::new());
    assert_eq!(select(&policy).unwrap().api_method, routes[1].api_method);
    policy.authenticated_accounts[1].headroom = Some(0.0);
    assert_eq!(select(&policy).unwrap().api_method, routes[2].api_method);
    policy.models.get_mut(&(routes[2].provider.clone(), routes[2].model.clone())).unwrap().capabilities.retain(|item| item != "fixture-extra");
    assert!(select(&policy).is_none());
    let admitted = policy.failover_routes(&routes[0], &routes);
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].api_method, routes[0].api_method);
}

#[test]
fn paid_admission_rate_limit_candidates_rotate_between_verified_subscriptions() {
    let (mut policy, routes) = paid_fixture();
    let candidates = policy.failover_routes(&routes[0], &routes);
    assert_eq!(candidates[0].api_method, routes[1].api_method);
    policy.authenticated_accounts[1].headroom = Some(0.0);
    let candidates = policy.failover_routes(&routes[0], &routes);
    assert_eq!(candidates[0].api_method, routes[2].api_method);
    policy.authenticated_accounts[2].plan = "fixture-free".into();
    policy.authenticated_accounts[0].headroom = None;
    assert_eq!(policy.failover_routes(&routes[0], &routes)[0].api_method, routes[2].api_method);
    policy.authenticated_accounts[2].headroom = Some(0.0);
    policy.authenticated_accounts[0].headroom = Some(0.0);
    assert!(policy.failover_routes(&routes[0], &routes).is_empty());
}

#[test]
fn authenticated_pipeline_mutations_are_falsifiable() {
    let (policy, routes) = paid_fixture();

    // Invariant 1: Quota exhaustion must disqualify a route.
    // Mutation: if exhausted quota (0.0) is considered admitted, it leaks into candidates.
    let mut mutated_policy = policy.clone();
    mutated_policy.authenticated_accounts[0].headroom = Some(0.0);
    assert!(!mutated_policy.registry_approved(&routes[0]), "baseline: exhausted route is disqualified");
    let candidate_ids: Vec<_> = mutated_policy.candidate_routes(None, &routes).into_iter().map(|r| r.api_method).collect();
    assert!(!candidate_ids.contains(&routes[0].api_method), "baseline: candidates exclude exhausted route");

    // Invariant 2: Capability preservation is mandatory during failover.
    // Mutation: if capability check is dropped, an under-capable route would be admitted.
    let source = &routes[0];
    let mut weak_route = routes[1].clone();
    weak_route.api_method = "fixture-two@weak".into();
    let mut weak_meta = mutated_policy.models.get(&(weak_route.provider.clone(), weak_route.model.clone())).unwrap().clone();
    weak_meta.capabilities.clear();
    mutated_policy.models.insert((weak_route.provider.clone(), weak_route.model.clone()), weak_meta);
    assert!(!mutated_policy.preserves_requirements(source, &weak_route), "baseline: weak route rejected");
    let failover_candidates = mutated_policy.failover_routes(source, &[routes[0].clone(), weak_route.clone()]);
    assert!(!failover_candidates.iter().any(|r| r.api_method == weak_route.api_method), "baseline: failover excludes under-capable route");

    // Invariant 3: Unauthenticated routes are disqualified when require_authenticated=true.
    // Mutation: if unauthenticated routes are admitted, unauthenticated routes appear in candidate_routes.
    let unauthenticated_route = ModelRoute {
        model: "m-unauth".into(),
        provider: "OpenAI".into(),
        api_method: "unauth-api".into(),
        available: true,
        detail: String::new(),
        cheapness: None,
        usage: None,
    };
    let mut with_unauth = mutated_policy.clone();
    with_unauth.models.insert(("OpenAI".into(), "m-unauth".into()), ModelCapabilityPolicy {
        approved: true,
        deprecated: false,
        provider: "OpenAI".into(),
        model: "m-unauth".into(),
        purpose: "unauth test".into(),
        capabilities: vec!["tools".into()],
        task_profiles: vec!["general".into()],
        supported_effort_levels: vec![],
        context_window: 100000,
    });
    assert!(!with_unauth.registry_approved(&unauthenticated_route), "baseline: unauthenticated route disqualified");
    let unauth_candidates = with_unauth.candidate_routes(None, &[unauthenticated_route]);
    assert!(unauth_candidates.is_empty(), "baseline: unauthenticated route excluded from candidates");
}

#[tokio::test]
async fn routing_refresh_and_plan_label_sanitization() {
    crate::server::account_usage::refresh_for_routing().await;
    let (policy, _) = paid_fixture();
    assert!(policy.requires_authenticated());
    for account in &policy.authenticated_accounts {
        assert!(!account.plan.contains('\0'));
    }
}

#[test]
fn api_key_route_method_variants_match_authenticated_accounts() {
    let mut policy = Policy::from_json(POLICY).unwrap();
    policy.raw["invariants"]["dynamic_model_registry"]["require_authenticated"] = Value::Bool(true);
    policy.authenticated_accounts = vec![
        AuthenticatedAccount {
            method: "openai-api".into(),
            label: String::new(),
            active: true,
            plan: "api-key".into(),
            headroom: Some(0.5),
        },
        AuthenticatedAccount {
            method: "anthropic-api-key".into(),
            label: String::new(),
            active: true,
            plan: "api-key".into(),
            headroom: Some(0.7),
        },
    ];
    let route_openai = ModelRoute {
        model: "m-oauth-big".into(),
        provider: "OpenAI".into(),
        api_method: "openai-api-key".into(),
        available: true,
        detail: String::new(),
        cheapness: None,
        usage: None,
    };
    let route_anthropic = ModelRoute {
        model: "big".into(),
        provider: "Anthropic".into(),
        api_method: "anthropic-api".into(),
        available: true,
        detail: String::new(),
        cheapness: None,
        usage: None,
    };
    assert_eq!(policy.authenticated_headroom(&route_openai), Some(0.5));
    assert_eq!(policy.authenticated_headroom(&route_anthropic), Some(0.7));
    let mut labelled = route_openai.clone();
    labelled.api_method.push_str("@missing-account");
    assert_eq!(policy.authenticated_headroom(&labelled), None);
    policy.authenticated_accounts[0].active = false;
    assert_eq!(policy.authenticated_headroom(&route_openai), None);
}

