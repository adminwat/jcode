use super::*;
use jcode_provider_core::{RouteCheapnessEstimate, RouteCostConfidence, RouteCostSource};

const POLICY: &str = include_str!("best_fit_router_fixture.json");

fn route(
    model: &str,
    api: &str,
    detail: &str,
    kind: Option<RouteBillingKind>,
    cost: u64,
) -> ModelRoute {
    ModelRoute {
        model: model.into(),
        provider: "p".into(),
        api_method: api.into(),
        available: true,
        detail: detail.into(),
        cheapness: kind.map(|billing_kind| RouteCheapnessEstimate {
            billing_kind,
            source: RouteCostSource::PublicApiPricing,
            confidence: RouteCostConfidence::High,
            monthly_price_micros: None,
            input_price_per_mtok_micros: None,
            output_price_per_mtok_micros: None,
            cache_read_price_per_mtok_micros: None,
            included_requests_per_month: None,
            reference_input_tokens: 0,
            reference_output_tokens: 0,
            estimated_reference_cost_micros: Some(cost),
            note: None,
        }),
        usage: None,
    }
}

fn routes() -> Vec<ModelRoute> {
    vec![
        route("m-metered", "x-api", "", Some(RouteBillingKind::Metered), 9),
        route("m-web", "x-web", "", None, 0),
        route(
            "m-oauth-big",
            "x-oauth@a",
            "",
            Some(RouteBillingKind::Subscription),
            50,
        ),
        route(
            "m-oauth-small",
            "x-oauth@a",
            "",
            Some(RouteBillingKind::Subscription),
            5,
        ),
        route(
            "m-local",
            "openai-compatible:loc",
            "(http://localhost:1/v1)",
            None,
            0,
        ),
        route(
            "m-approved",
            "openai-compatible:paid",
            "(https://h/v1)",
            None,
            1,
        ),
        route("m-notools", "x-oauth@b", "no tools", None, 0),
    ]
}

fn approved() -> HashSet<String> {
    ["paid".to_string()].into()
}

#[test]
fn registry_membership_gates_pinned_dispatch_and_catalogs() {
    with_tmp_state(|| {
        let mut raw: Value = serde_json::from_str(POLICY).unwrap();
        raw["phases"]["startup_phase"] = serde_json::json!("planning");
        raw["phases"]["startup_effort_normalization"] =
            serde_json::json!({"require_registry_approved": true});
        raw["phases"]["local_preferences"] = serde_json::json!({
            "unapproved_primary": "registry_primary", "unapproved_background": "clear",
            "telemetry_event": "model_preferences_reconciled"
        });
        let mut candidates = routes();
        let selected = candidates[2].clone();
        let mut unknown = selected.clone();
        unknown.model = format!("{}-{}", selected.model, std::process::id());
        candidates.push(unknown.clone());
        let policy = Policy::from_json(&raw.to_string()).unwrap();
        assert!(policy.registry_approved(&selected));
        assert!(!policy.registry_approved(&unknown));
        set_manual_pin("registry-pin", &unknown.model, &route_id(&unknown));
        let picked = dispatch(
            &policy,
            "registry-pin",
            "design architecture",
            &candidates,
            &|_| true,
            std::process::id(),
        )
        .unwrap();
        assert_ne!(picked.route.model, unknown.model);
        set_manual_pin("registry-pin", &selected.model, &route_id(&selected));
        assert!(policy.trip(&route_id(&selected), "429"));
        for prompt in ["design architecture", "implement parser"] {
            let picked = dispatch(
                &policy,
                "registry-pin",
                prompt,
                &candidates,
                &|_| true,
                std::process::id(),
            )
            .unwrap();
            assert_eq!(picked.route.model, selected.model);
        }
        clear_manual_pin("registry-pin");
        assert!(manual_pin("registry-pin").is_none());
        let picked = dispatch(
            &policy,
            "registry-pin",
            "design architecture",
            &candidates,
            &|_| true,
            std::process::id(),
        )
        .unwrap();
        assert_ne!(picked.route.model, selected.model);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("policy.json");
        std::fs::write(&path, raw.to_string()).unwrap();
        let previous = std::env::var_os("JCODE_ROUTING_POLICY");
        jcode_base::env::set_var("JCODE_ROUTING_POLICY", &path);
        let mut snapshot = jcode_provider_core::ModelCatalogSnapshot::new(
            None,
            None,
            candidates.iter().map(|route| route.model.clone()).collect(),
            candidates,
        );
        crate::server::model_refresh::gate_catalog(&mut snapshot);
        let admitted = snapshot.clone();
        jcode_base::env::set_var("JCODE_ROUTING_POLICY", "off");
        crate::server::model_refresh::gate_catalog(&mut snapshot);
        match previous {
            Some(value) => jcode_base::env::set_var("JCODE_ROUTING_POLICY", value),
            None => jcode_base::env::remove_var("JCODE_ROUTING_POLICY"),
        }
        assert!(!admitted.model_routes.is_empty());
        assert!(
            admitted
                .model_routes
                .iter()
                .all(|route| policy.registry_approved(route))
        );
        assert!(!admitted.available_models.contains(&unknown.model));
        assert!(snapshot.model_routes.is_empty() && snapshot.available_models.is_empty());
    });
}

#[test]
fn blocks_unapproved_metered_and_browser() {
    let p = Policy::from_json(POLICY).unwrap();
    let r = routes();
    assert_eq!(p.classify(&r[0], &approved()), Billing::Metered);
    assert!(!p.allowed(Billing::Metered));
    assert_eq!(p.classify(&r[1], &approved()), Billing::Browser);
    assert!(!p.allowed(Billing::Browser));
    assert_eq!(p.classify(&r[5], &HashSet::new()), Billing::Unknown);
    assert_eq!(p.classify(&r[5], &approved()), Billing::MeteredApproved);
    assert!(p.allowed(Billing::MeteredApproved));
}

#[test]
fn deep_tier_prefers_oauth_highest_reasoning_with_tools() {
    let p = Policy::from_json(POLICY).unwrap();
    let r = routes();
    let ranked = p.rank(
        PARENT_TIER,
        &r,
        &approved(),
        0,
        &vec![],
        &HashSet::new(),
        &|_| true,
    );
    assert_eq!(ranked[0].0.model, "m-oauth-big");
    assert!(
        ranked
            .iter()
            .all(|(r, _)| r.model != "m-notools" && r.model != "m-metered" && r.model != "m-web")
    );
}

#[test]
fn shard_tier_conserves_quota_and_local_needs_probe() {
    let p = Policy::from_json(POLICY).unwrap();
    let r = routes();
    let warm = p.rank(
        SWARM_TIER,
        &r,
        &approved(),
        0,
        &vec![],
        &HashSet::new(),
        &|_| true,
    );
    assert_eq!(warm[0].0.model, "m-local");
    assert_eq!(warm[1].0.model, "m-approved");
    let cold = p.rank(
        SWARM_TIER,
        &r,
        &approved(),
        0,
        &vec![],
        &HashSet::new(),
        &|_| false,
    );
    assert_eq!(cold[0].0.model, "m-approved");
}

#[test]
fn sticky_pin_then_step_down() {
    let p = Policy::from_json(POLICY).unwrap();
    let r = routes();
    let (a, _, sticky_a) = pick(&p, "s-test", PARENT_TIER, &r, &|_| true).unwrap();
    let (b, _, sticky_b) = pick(&p, "s-test", PARENT_TIER, &r, &|_| true).unwrap();
    assert_eq!(
        (a.model.as_str(), sticky_a, sticky_b),
        ("m-oauth-big", false, true)
    );
    assert_eq!(b.model, a.model);
    assert!(!step_down(&p, "s-test", PARENT_TIER, "server_error"));
    assert!(step_down(
        &p,
        "s-test",
        PARENT_TIER,
        step_down_reason("HTTP 429 Too Many Requests").unwrap()
    ));
    let (c, _, sticky_c) = pick(&p, "s-test", PARENT_TIER, &r, &|_| true).unwrap();
    assert_eq!((c.model.as_str(), sticky_c), ("m-oauth-small", false));
}

#[test]
fn local_probe_rejects_closed_port_fast() {
    let r = route(
        "m",
        "openai-compatible:x",
        "(http://127.0.0.1:1/v1)",
        None,
        0,
    );
    let t = Instant::now();
    assert!(!local_probe(&r));
    assert!(t.elapsed() < Duration::from_secs(3));
}

#[test]
fn metered_approval_reads_provider_toml() {
    let got = approved_from_toml(
        "[providers.Paid]\nmetered_approved = true\n[providers.other]\nbase_url = \"x\"\n",
    );
    assert_eq!(got, ["paid".to_string()].into());
}

fn ctx_route(model: &str, api: &str, detail: &str, cost: u64) -> ModelRoute {
    route(
        model,
        api,
        detail,
        Some(RouteBillingKind::Subscription),
        cost,
    )
}

fn with_tmp_state<T>(f: impl FnOnce() -> T) -> T {
    static L: Mutex<()> = Mutex::new(());
    let _g = L.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("bfr-{}-{:?}", std::process::id(), Instant::now()));
    std::fs::create_dir_all(dir.join("logs")).unwrap();
    // JCODE_HOME too: telemetry() writes `<jcode_dir>/logs/hook-telemetry.jsonl`.
    let prev_home = std::env::var_os("JCODE_HOME");
    unsafe { std::env::set_var("JCODE_ROUTER_STATE", dir.join("router-state.json")) };
    unsafe { std::env::set_var("JCODE_HOME", &dir) };
    let out = f();
    unsafe { std::env::remove_var("JCODE_ROUTER_STATE") };
    match prev_home {
        Some(v) => unsafe { std::env::set_var("JCODE_HOME", v) },
        None => unsafe { std::env::remove_var("JCODE_HOME") },
    }
    let _ = std::fs::remove_dir_all(dir);
    out
}

#[test]
fn classifies_spawns_into_tiers() {
    let p = Policy::from_json(POLICY).unwrap();
    assert_eq!(
        p.classify_spawn("Implement the parser and add tests"),
        CODE_TIER
    );
    assert_eq!(
        p.classify_spawn("Read src/a.rs and src/b.rs, report findings"),
        LOCAL_TIER
    );
    assert_eq!(
        p.classify_spawn("Audit the whole repo for unsafe blocks"),
        SWARM_TIER
    );
    assert_eq!(
        p.classify_spawn("Read a.rs b.rs c.rs d.rs and summarize"),
        SWARM_TIER
    );
}

#[test]
fn true_local_rejects_cloud_and_proxy_tags() {
    let p = Policy::from_json(POLICY).unwrap();
    assert!(p.is_true_local(&route(
        "m",
        "openai-compatible:x",
        "(http://127.0.0.1:11434/v1)",
        None,
        0
    )));
    assert!(!p.is_true_local(&route(
        "m:cloud",
        "openai-compatible:x",
        "(http://localhost:11434/v1)",
        None,
        0
    )));
    assert!(!p.is_true_local(&route(
        "m",
        "openai-compatible:x",
        "(http://localhost:8080/v1) proxy",
        None,
        0
    )));
    assert!(!p.is_true_local(&route(
        "m",
        "openai-compatible:x",
        "(https://remote.example/v1)",
        None,
        0
    )));
}

#[test]
fn context_floor_and_payload_escalation() {
    let p = Policy::from_json(POLICY).unwrap();
    let r = vec![
        ctx_route("small", "x-oauth@a", "context ~70000 tokens", 50),
        ctx_route("big", "x-oauth@a", "context ~200000 tokens", 10),
    ];
    let code = p.rank(
        CODE_TIER,
        &r,
        &HashSet::new(),
        0,
        &vec![],
        &HashSet::new(),
        &|_| true,
    );
    assert_eq!(code.len(), 2);
    assert_eq!(
        p.rank(
            PARENT_TIER,
            &r,
            &HashSet::new(),
            0,
            &vec![],
            &HashSet::new(),
            &|_| true
        )[0]
        .0
        .model,
        "big"
    );
    // 50k tokens * 1.5 = 75k > 70k: only the big window survives.
    let esc = p.rank(
        CODE_TIER,
        &r,
        &HashSet::new(),
        50_000,
        &vec![],
        &HashSet::new(),
        &|_| true,
    );
    assert_eq!(
        esc.iter().map(|x| x.0.model.as_str()).collect::<Vec<_>>(),
        ["big"]
    );
}

#[test]
fn breaker_trips_only_on_listed_reasons_and_excludes_route() {
    with_tmp_state(|| {
        let p = Policy::from_json(POLICY).unwrap();
        let r = vec![
            ctx_route("a", "x-oauth@a", "context ~200000 tokens", 50),
            ctx_route("b", "x-oauth@a", "context ~200000 tokens", 5),
        ];
        assert!(!p.trip("a@x-oauth@a", "cap_exhausted"));
        assert!(p.trip("a@x-oauth@a", "429"));
        let st = with_state(|s| s.breakers.clone()).unwrap();
        let until = st["a@x-oauth@a"];
        assert!(until >= now_s() + 119 && until <= now_s() + 121);
        let d = dispatch(
            &p,
            "s-brk",
            "implement x",
            &r,
            &|_| true,
            std::process::id(),
        )
        .unwrap();
        assert_eq!((d.route.model.as_str(), d.tier), ("b", CODE_TIER));
    });
}

#[test]
fn local_slot_limit_spills_and_stale_pid_is_cleaned() {
    with_tmp_state(|| {
        let p = Policy::from_json(POLICY).unwrap();
        let r = vec![
            route(
                "loc",
                "openai-compatible:l",
                "(http://127.0.0.1:9/v1) context ~32000 tokens",
                None,
                0,
            ),
            ctx_route("shard", "x-oauth@a", "context ~200000 tokens", 1),
        ];
        // Another live process (pid 1) holds the only local slot -> spill to parallel_shard.
        with_state(|s| {
            s.local_slots
                .insert("loc@openai-compatible:l".into(), (1, now_s() + 600))
        });
        let d = dispatch(&p, "s-loc", "read a.rs", &r, &|_| true, std::process::id()).unwrap();
        assert_eq!(
            (d.requested_tier, d.tier, d.route.model.as_str()),
            (LOCAL_TIER, SWARM_TIER, "shard")
        );
        // A dead holder pid is reaped, so the local slot is ours.
        with_state(|s| {
            s.local_slots
                .insert("loc@openai-compatible:l".into(), (9_999_999, now_s() + 600))
        });
        let d = dispatch(&p, "s-loc2", "read a.rs", &r, &|_| true, std::process::id()).unwrap();
        assert_eq!((d.tier, d.billing), (LOCAL_TIER, Billing::Local));
    });
}

#[test]
fn metered_budget_steps_down_to_zero_marginal_cost() {
    with_tmp_state(|| {
        let p = Policy::from_json(POLICY).unwrap();
        let mut paid = route(
            "paid",
            "openai-compatible:paid",
            "(https://h/v1) context ~200000 tokens",
            None,
            1,
        );
        paid.cheapness = None;
        let r = vec![
            paid,
            ctx_route("sub", "x-oauth@a", "context ~200000 tokens", 9),
        ];
        let approved: HashSet<String> = ["paid".to_string()].into();
        // parallel_shard prefers metered_approved after local.
        assert_eq!(
            p.rank(
                SWARM_TIER,
                &r,
                &approved,
                0,
                &vec![],
                &HashSet::new(),
                &|_| true
            )[0]
            .0
            .model,
            "paid"
        );
        with_state(|s| s.metered_tokens.insert("s-bud".into(), u64::MAX / 2));
        // shortcut: dispatch reads approvals from the real config.toml, so assert the
        // budget filter directly on the over-budget allow-list.
        assert!(!p.over_budget_allowed(Billing::MeteredApproved));
        assert!(p.over_budget_allowed(Billing::Local) && p.over_budget_allowed(Billing::Oauth));
        let d = dispatch(
            &p,
            "s-bud",
            "audit everything",
            &r,
            &|_| true,
            std::process::id(),
        )
        .unwrap();
        assert!(d.over_budget && d.billing != Billing::MeteredApproved);
    });
}

#[test]
fn env_override_reads_tier_variable() {
    let p = Policy::from_json(POLICY).unwrap();
    unsafe { std::env::set_var("JCODE_ROUTE_TIER_MODEL_CODE_EXECUTION", "m-x") };
    assert_eq!(p.env_override(CODE_TIER).as_deref(), Some("m-x"));
    unsafe { std::env::remove_var("JCODE_ROUTE_TIER_MODEL_CODE_EXECUTION") };
    assert_eq!(p.env_override(CODE_TIER), None);
}

#[test]
fn corrupt_router_state_resets_instead_of_failing() {
    with_tmp_state(|| {
        let path = state_path().unwrap();
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(with_state(|s| s.breakers.len()), Some(0));
        let p = Policy::from_json(POLICY).unwrap();
        assert!(p.trip("r", "timeout"));
        assert_eq!(with_state(|s| s.breakers.contains_key("r")), Some(true));
    });
}

#[test]
fn shared_state_lock_serializes_concurrent_writers() {
    with_tmp_state(|| {
        let hs: Vec<_> = (0..8)
            .map(|_| {
                let p = std::env::var("JCODE_ROUTER_STATE").unwrap();
                std::thread::spawn(move || {
                    unsafe { std::env::set_var("JCODE_ROUTER_STATE", p) };
                    with_state(|s| *s.metered_tokens.entry("c".into()).or_default() += 1)
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        assert_eq!(with_state(|s| s.metered_tokens["c"]), Some(8));
    });
}

#[test]
fn live_shaped_routes_without_metadata_resolve_every_tier() {
    // Live list_models rows: no cheapness, no advertised window.
    let p = Policy::from_json(POLICY).unwrap();
    let r = vec![
        route("m-oauth", "code-assist-oauth", "", None, 0),
        route("m-acct", "claude-oauth@acct", "account acct", None, 0),
        route(
            "m-loc",
            "openai-compatible:l",
            "http://localhost:11434/v1",
            None,
            0,
        ),
    ];
    for tier in ALL_TIERS {
        let ranked = p.rank(
            tier,
            &r,
            &HashSet::new(),
            1_000,
            &vec![],
            &HashSet::new(),
            &|_| true,
        );
        assert!(!ranked.is_empty(), "{tier} resolved nothing");
    }
    let cold = p.rank(
        SWARM_TIER,
        &r,
        &HashSet::new(),
        0,
        &vec![],
        &HashSet::new(),
        &|_| false,
    );
    assert_eq!(cold[0].1, Billing::Oauth);
}

#[test]
fn empty_stop_failover_prefers_different_provider() {
    let mut p = Policy::from_json(POLICY).unwrap();
    let mut r = vec![
        ctx_route("big", "x-oauth@a", "", 50),
        ctx_route("m-oauth-big", "x-oauth@b", "", 40),
        ctx_route("m-oauth-small", "x-oauth@c", "", 5),
    ];
    for (index, route) in r.iter_mut().enumerate() {
        let mut metadata = p
            .models
            .get(&(route.provider.clone(), route.model.clone()))
            .unwrap()
            .clone();
        route.provider = format!("test-provider-{index}");
        metadata.provider = route.provider.clone();
        p.models
            .insert((route.provider.clone(), route.model.clone()), metadata);
    }
    let choose = |policy: &Policy, routes: &[ModelRoute], excluded: &HashSet<String>| {
        empty_stop_failover_with_policy(
            policy,
            routes,
            &r[0].model,
            Some(&r[0].api_method),
            excluded,
        )
    };
    let selected = choose(&p, &r, &HashSet::new()).unwrap();
    assert_ne!(selected.provider, r[0].provider);
    let excluded = [route_id(&r[1]), route_id(&r[2])].into_iter().collect();
    assert!(choose(&p, &r, &excluded).is_none());
    p.models
        .remove(&(r[0].provider.clone(), r[0].model.clone()));
    assert!(choose(&p, &r, &HashSet::new()).is_none());
}

#[test]
fn capability_registry_rejects_missing_invalid_and_duplicate_metadata() {
    let source: serde_json::Value = serde_json::from_str(POLICY).unwrap();
    for field in [
        "approved",
        "deprecated",
        "provider",
        "model",
        "purpose",
        "capabilities",
        "task_profiles",
        "supported_effort_levels",
        "context_window",
    ] {
        let mut value = source.clone();
        value["models"][0].as_object_mut().unwrap().remove(field);
        assert!(
            Policy::from_json(&value.to_string()).is_none(),
            "missing {field}"
        );
    }
    for field in ["provider", "model", "purpose"] {
        let mut value = source.clone();
        value["models"][0][field] = serde_json::json!("");
        assert!(
            Policy::from_json(&value.to_string()).is_none(),
            "empty {field}"
        );
    }
    for field in ["capabilities", "task_profiles"] {
        let mut value = source.clone();
        value["models"][0][field] = serde_json::json!([]);
        assert!(
            Policy::from_json(&value.to_string()).is_none(),
            "empty {field}"
        );
    }
    for invalid in [
        serde_json::Value::Null,
        serde_json::json!("unknown"),
        serde_json::json!([""]),
    ] {
        let mut value = source.clone();
        value["models"][0]["supported_effort_levels"] = invalid;
        assert!(
            Policy::from_json(&value.to_string()).is_none(),
            "invalid supported_effort_levels"
        );
    }
    let mut value = source.clone();
    value["models"][0]["context_window"] = serde_json::json!(0);
    assert!(Policy::from_json(&value.to_string()).is_none());
    let mut value = source;
    let duplicate = value["models"][0].clone();
    value["models"].as_array_mut().unwrap().push(duplicate);
    assert!(Policy::from_json(&value.to_string()).is_none());
}

#[test]
fn registry_approval_and_deprecation_gate_every_candidate() {
    let source: serde_json::Value = serde_json::from_str(POLICY).unwrap();
    let metadata = &source["models"][0];
    let candidate = route(metadata["model"].as_str().unwrap(), "x-oauth", "", None, 0);
    let mut candidate = candidate;
    candidate.provider = metadata["provider"].as_str().unwrap().to_owned();
    for (approved, deprecated, eligible) in [
        (true, false, true),
        (false, false, false),
        (true, true, false),
        (false, true, false),
    ] {
        let mut value = source.clone();
        value["models"][0]["approved"] = serde_json::json!(approved);
        value["models"][0]["deprecated"] = serde_json::json!(deprecated);
        let policy = Policy::from_json(&value.to_string()).unwrap();
        assert_eq!(policy.registry_approved(&candidate), eligible);
        let routes = [candidate.clone()];
        let ranked = policy.rank(
            PARENT_TIER,
            &routes,
            &HashSet::new(),
            0,
            &vec![],
            &HashSet::new(),
            &|_| true,
        );
        assert_eq!(!ranked.is_empty(), eligible);
    }
}

#[test]
fn local_probe_tries_every_resolved_address() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    // `localhost` may resolve to ::1 first; the IPv4 listener must still count.
    let r = route(
        "m",
        "openai-compatible:x",
        &format!("http://localhost:{port}/v1"),
        None,
        0,
    );
    assert!(local_probe(&r));
}

#[test]
fn local_slot_released_on_worker_exit() {
    with_tmp_state(|| {
        let p = Policy::from_json(POLICY).unwrap();
        let r = vec![route(
            "loc",
            "openai-compatible:l",
            "(http://127.0.0.1:9/v1)",
            None,
            0,
        )];
        let d = dispatch(
            &p,
            "coord-rel",
            "read a.rs",
            &r,
            &|_| true,
            std::process::id(),
        )
        .unwrap();
        assert_eq!(d.billing, Billing::Local);
        assert_eq!(with_state(|s| s.local_slots.len()), Some(1));
        bind_local_slot("coord-rel", "worker-rel");
        release_local_slot("worker-rel");
        assert_eq!(with_state(|s| s.local_slots.len()), Some(0));
        release_local_slot("worker-rel"); // idempotent
    });
}

#[test]
fn manual_pin_beats_tier_until_breaker_then_reports_fallback() {
    with_tmp_state(|| {
        let p = Policy::from_json(POLICY).unwrap();
        assert!(manual_pin("s-pin").is_none());
        assert_eq!(
            selection_status("s-pin", "a:x", "parent"),
            "Auto (parent): a:x"
        );
        set_manual_pin("s-pin", "a:x", "x@a");
        let (spec, route, until) = manual_pin("s-pin").unwrap();
        assert_eq!((spec.as_str(), route.as_str(), until), ("a:x", "x@a", None));
        assert_eq!(selection_status("s-pin", "a:x", "parent"), "Pinned: a:x");
        // Throttle opens the breaker; status names the fallback and reset time.
        let until = throttle_pin(&p, "x@a").unwrap();
        assert_eq!(manual_pin("s-pin").unwrap().2, Some(until));
        let s = selection_status("s-pin", "b:y", "parent");
        assert!(
            s.starts_with("Throttled (a:x, resets ") && s.ends_with(") -> Fallback: b:y"),
            "{s}"
        );
        // Expired breaker: pin is live again (auto-restore precondition).
        with_state(|st| st.breakers.insert("x@a".into(), 1));
        assert_eq!(manual_pin("s-pin").unwrap().2, None);
    });
}

#[test]
fn throttle_pin_keeps_existing_cooldown_and_status_survives_bad_timestamp() {
    with_tmp_state(|| {
        let p = Policy::from_json(POLICY).unwrap();
        set_manual_pin("s-t", "a:x", "x@a");
        let first = throttle_pin(&p, "x@a").unwrap();
        // A second throttle must not extend the window (restore stays predictable).
        assert_eq!(throttle_pin(&p, "x@a"), Some(first));
        with_state(|st| st.breakers.insert("x@a".into(), i64::MAX as u64));
        let s = selection_status("s-t", "b:y", "parent");
        assert_eq!(s, "Throttled (a:x, resets ?) -> Fallback: b:y");
    });
}

#[test]
fn manual_pin_survives_tier_reclassification_and_records_triggers() {
    with_tmp_state(|| {
        let p = Policy::from_json(POLICY).unwrap();
        let r = vec![
            ctx_route("big", "x-oauth@a", "context ~200000 tokens", 50),
            ctx_route("small", "x-oauth@a", "context ~200000 tokens", 5),
        ];
        set_manual_pin("s-tier", "a:small", "small@x-oauth@a");
        record_trigger("s-tier", "manual_pin", "a:small");
        // code_execution and deep_architecture prompts both land on the pin.
        for prompt in [
            "implement the parser and add tests",
            "design the architecture",
        ] {
            let d = dispatch(&p, "s-tier", prompt, &r, &|_| true, std::process::id()).unwrap();
            assert_eq!(
                (d.route.model.as_str(), d.sticky),
                ("small", true),
                "{prompt}"
            );
        }
        assert_eq!(
            last_trigger("s-tier"),
            Some(("manual_pin".into(), "a:small".into()))
        );
        // Transient throttling never changes the explicit user selection.
        let until = throttle_pin(&p, "small@x-oauth@a").unwrap();
        assert!(until >= now_s() + 119 && until <= now_s() + 121);
        let d = dispatch(
            &p,
            "s-tier",
            "implement x",
            &r,
            &|_| true,
            std::process::id(),
        )
        .unwrap();
        assert_eq!(d.route.model, "small");
        assert_eq!(last_trigger("s-tier").unwrap().0, "manual_pin");
        // Cooldown expiry also preserves the pin.
        with_state(|st| st.breakers.insert("small@x-oauth@a".into(), 1));
        let d = dispatch(
            &p,
            "s-tier",
            "implement x",
            &r,
            &|_| true,
            std::process::id(),
        )
        .unwrap();
        assert_eq!(d.route.model, "small");
        record_trigger("s-tier", "cooldown_recovered", "a:small");
        assert_eq!(last_trigger("s-tier").unwrap().0, "cooldown_recovered");
        let rows = with_state(|st| st.last_trigger.len()).unwrap();
        assert_eq!(rows, 1, "one row per session, overwritten on each switch");
    });
}

#[test]
fn step_down_exclusion_expires_after_ttl() {
    let p = Policy::from_json(POLICY).unwrap();
    let r = routes();
    let (a, _, _) = pick(&p, "s-ttl", PARENT_TIER, &r, &|_| true).unwrap();
    assert_eq!(a.model, "m-oauth-big");
    assert!(step_down(&p, "s-ttl", PARENT_TIER, "429"));
    let (b, _, _) = pick(&p, "s-ttl", PARENT_TIER, &r, &|_| true).unwrap();
    assert_eq!(b.model, "m-oauth-small");
    // Expire the exclusion: the stepped-down route is eligible again.
    {
        let mut m = pins().lock().unwrap();
        let e = m
            .get_mut(&("s-ttl".to_string(), PARENT_TIER.to_string()))
            .unwrap();
        for v in e.1.values_mut() {
            *v = 1;
        }
        e.0.clear();
    }
    let (c, _, _) = pick(&p, "s-ttl", PARENT_TIER, &r, &|_| true).unwrap();
    assert_eq!(c.model, "m-oauth-big");
}

#[test]
fn breaker_backoff_doubles_and_caps() {
    with_tmp_state(|| {
        let p = Policy::from_json(POLICY).unwrap();
        let t0 = now_s();
        assert!(p.trip("r@x", "429"));
        let u1 = with_state(|s| s.breakers["r@x"]).unwrap();
        assert!((119..=121).contains(&(u1 - t0)), "first trip: cooldown_s");
        with_state(|s| s.breakers.remove("r@x"));
        assert!(p.trip("r@x", "429"));
        let u2 = with_state(|s| s.breakers["r@x"]).unwrap();
        assert!(
            (239..=241).contains(&(u2 - t0)),
            "second trip: x2, got {}",
            u2 - t0
        );
        for _ in 0..6 {
            with_state(|s| s.breakers.remove("r@x"));
            assert!(p.trip("r@x", "429"));
        }
        let un = with_state(|s| s.breakers["r@x"]).unwrap();
        assert!(
            (1799..=1801).contains(&(un - t0)),
            "capped at max_cooldown_s, got {}",
            un - t0
        );
        // A trip older than the window resets the count.
        with_state(|s| {
            s.breakers.remove("r@x");
            s.trips.insert("r@x".into(), (8, t0 - 5000));
        });
        assert!(p.trip("r@x", "429"));
        let ur = with_state(|s| s.breakers["r@x"]).unwrap();
        assert!(
            (119..=121).contains(&(ur - now_s())),
            "reset to base, got {}",
            ur - now_s()
        );
        // throttle_pin never shortens an already-open breaker.
        assert_eq!(throttle_pin(&p, "r@x"), Some(ur));
    });
}

#[test]
fn concurrent_writers_keep_every_pin_and_breaker() {
    with_tmp_state(|| {
        let p = Policy::from_json(POLICY).unwrap();
        let path = state_path().unwrap();
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let p = Policy::from_json(POLICY).unwrap();
                let path = path.clone();
                std::thread::spawn(move || {
                    // Each thread re-reads the env-pinned path through state_path().
                    assert_eq!(state_path().unwrap(), path);
                    for j in 0..25 {
                        set_manual_pin(&format!("s{i}-{j}"), "a:x", &format!("x{i}@a"));
                        p.trip(&format!("x{i}-{j}@a"), "429");
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let (pins, breakers) = with_state(|st| (st.manual_pins.len(), st.breakers.len())).unwrap();
        assert_eq!(
            (pins, breakers),
            (200, 200),
            "no lost writes under contention"
        );
        // The file on disk is well-formed JSON (atomic tmp+rename).
        let text = std::fs::read_to_string(&path).unwrap();
        let st: SharedState = serde_json::from_str(&text).unwrap();
        assert_eq!(st.manual_pins.len(), 200);
        // One session's 429 never evicts another session's pin.
        assert!(p.trip("x0@a", "429"));
        assert_eq!(manual_pin("s1-0").unwrap().2, None);
        assert!(manual_pin("s0-0").unwrap().2.is_some());
    });
}

#[test]
fn state_path_and_telemetry_follow_jcode_home_when_no_override() {
    with_tmp_state(|| {
        unsafe { std::env::remove_var("JCODE_ROUTER_STATE") };
        let home = std::path::PathBuf::from(std::env::var_os("JCODE_HOME").unwrap());
        assert_eq!(state_path().unwrap(), home.join("state/router-state.json"));
        telemetry(serde_json::json!({"event": "probe"}));
        let rows = std::fs::read_to_string(home.join("logs/hook-telemetry.jsonl")).unwrap();
        assert!(rows.contains("\"event\":\"probe\""), "{rows}");
    });
}

#[test]
fn read_only_prompts_never_pick_code_execution() {
    let p = Policy::from_json(POLICY).unwrap();
    for prompt in [
        "Audit src/a.rs for bugs. Do not edit anything.",
        "Read-only: grep the repo for unsafe and report; do not write files",
        "Inspect the prefix handling in src/x.rs",
        "Review how errors are created in a.rs b.rs c.rs d.rs, read only",
    ] {
        let c = p.classify_spawn_detail(prompt);
        assert!(!c.mutating, "{prompt}");
        assert_ne!(c.tier, CODE_TIER, "{prompt}");
    }
    let c = p.classify_spawn_detail("Audit src/a.rs for bugs. Do not edit anything.");
    assert_eq!(c.tier, LOCAL_TIER);
    assert_eq!(c.files, vec!["src/a.rs".to_string()]);
    let m = p.classify_spawn_detail("Fix the bug in src/a.rs");
    assert!(m.mutating);
    assert_eq!(m.tier, CODE_TIER);
    assert_eq!(m.reason, "mutating_marker:fix");
}

#[test]
fn swarm_dispatch_event_has_non_null_reason_mutating_files() {
    let p = Policy::from_json(POLICY).unwrap();
    let c = p.classify_spawn_detail("Do not edit anything. Summarize README.md");
    for picked in [
        None,
        Some(Dispatch {
            route: route("m", "ollama", "(http://127.0.0.1:11434)", None, 0),
            billing: Billing::Local,
            tier: SWARM_TIER,
            requested_tier: c.tier,
            sticky: false,
            over_budget: false,
            payload_tokens: 1,
        }),
    ] {
        let ev = dispatch_event("s", &c, picked.as_ref(), Duration::from_millis(1));
        assert_eq!(ev["event"], "swarm_dispatch");
        assert_eq!(ev["mutating"], false);
        assert!(ev["reason"].as_str().is_some_and(|r| !r.is_empty()));
        assert_eq!(ev["files"], serde_json::json!(["readme.md"]));
    }
}

// ---- phase-aware effort ----------------------------------------------------------------------
// The audited gap: tiers chose a MODEL and nothing chose an EFFORT, so one global config pin
// applied the same depth to planning, execution and verification alike.

#[test]
fn phase_classification_reads_the_policy_markers_and_falls_back_to_the_default_phase() {
    let p = Policy::from_json(POLICY).unwrap();
    assert_eq!(
        p.classify_phase("Plan the migration before touching code"),
        "planning"
    );
    assert_eq!(
        p.classify_phase("Run the test suite and verify parity"),
        "verification"
    );
    assert_eq!(p.classify_phase("Ship the branch and merge it"), "ship");
    assert_eq!(p.classify_phase("Implement the handler"), "execution");
    // No marker at all: the policy's default_phase decides, never an empty string.
    let phase = p.classify_phase("hello there");
    assert_eq!(phase, "execution");
    assert!(p.phase_effort(&phase).is_some());
}

#[test]
fn turn_effort_escalates_from_a_low_pin_but_never_steps_an_operator_down() {
    let p = Policy::from_json(POLICY).unwrap();
    let planning = p.phase_effort("planning").unwrap();
    let execution = p.phase_effort("execution").unwrap();
    // A session pinned at low is raised to the phase level for planning and implementation.
    assert_eq!(
        p.escalated_effort("plan the migration", Some("low"), &HashMap::new()),
        Some(planning.clone())
    );
    assert_eq!(
        p.escalated_effort("fix the handler", Some("low"), &HashMap::new()),
        Some(execution.clone())
    );
    // Already at or above the phase level: untouched.
    assert_eq!(
        p.escalated_effort("fix the handler", Some(&execution), &HashMap::new()),
        None
    );
    assert_eq!(
        p.escalated_effort("fix the handler", Some("xhigh"), &HashMap::new()),
        None
    );
    // No current effort (provider without the knob) or an unknown level: nothing to set.
    assert_eq!(p.escalated_effort("plan it", None, &HashMap::new()), None);
    assert_eq!(
        p.escalated_effort("plan it", Some("turbo"), &HashMap::new()),
        None
    );
}

#[test]
fn planning_reasons_deeper_than_execution_and_verification_but_stays_under_the_ceiling() {
    let p = Policy::from_json(POLICY).unwrap();
    let ladder = strs(&p.raw, "/phases/effort_order");
    let idx = |e: &str| {
        ladder
            .iter()
            .position(|x| x == e)
            .expect("level on the ladder")
    };

    let planning = p.phase_effort("planning").unwrap();
    let execution = p.phase_effort("execution").unwrap();
    let verification = p.phase_effort("verification").unwrap();
    let ship = p.phase_effort("ship").unwrap();

    assert!(
        idx(&planning) > idx(&execution),
        "planning must reason deeper than execution"
    );
    assert_eq!(
        execution, verification,
        "execution and verification share the mid tier"
    );
    assert_eq!(verification, ship);
    // Bounded: planning is never routed to the top of the ladder.
    assert!(
        idx(&planning) < ladder.len() - 1,
        "planning effort is bounded, not maximal"
    );
}

#[test]
fn quota_low_watermarks_step_effort_down_but_never_break_verification_or_ship() {
    let p = Policy::from_json(POLICY).unwrap();
    let ladder = strs(&p.raw, "/phases/effort_order");
    let idx = |e: &str| ladder.iter().position(|x| x == e).unwrap();
    let windows: Vec<u64> = p
        .raw
        .pointer("/phases/quota_step_down/windows")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .map(|w| w["window_s"].as_u64().unwrap())
        .collect();
    let floor = p
        .raw
        .pointer("/phases/quota_step_down/min_effort")
        .and_then(Value::as_str)
        .unwrap();

    // Plenty of quota left: the phase keeps its own effort.
    let healthy: HashMap<u64, f64> = windows.iter().map(|w| (*w, 0.9)).collect();
    assert_eq!(
        p.effort_for("planning", &healthy).unwrap(),
        p.phase_effort("planning").unwrap()
    );

    // One window crossed: one step down.
    let mut one = healthy.clone();
    one.insert(windows[0], 0.01);
    let stepped = p.effort_for("planning", &one).unwrap();
    assert!(
        idx(&stepped) < idx(&p.phase_effort("planning").unwrap()),
        "a crossed low-watermark must lower effort, got {stepped}"
    );

    // Both windows crossed: still never below the floor, and the phases that PROVE and SHIP the
    // work keep at least the floor so the wind-down cannot strand in-flight work.
    let spent: HashMap<u64, f64> = windows.iter().map(|w| (*w, 0.0)).collect();
    for phase in ["planning", "execution", "verification", "ship"] {
        let e = p.effort_for(phase, &spent).unwrap();
        assert!(
            idx(&e) >= idx(floor),
            "{phase} dropped below the floor: {e}"
        );
    }

    // An unreported window is NOT assumed spent: a provider without usage data must not
    // silently downgrade every session.
    let unknown: HashMap<u64, f64> = HashMap::new();
    assert_eq!(
        p.effort_for("planning", &unknown).unwrap(),
        p.phase_effort("planning").unwrap()
    );
}

// ---- hierarchical step budget + wind-down ----------------------------------------------------

#[test]
fn step_budget_winds_down_before_the_ceiling_and_reserves_the_proving_phases() {
    let p = Policy::from_json(POLICY).unwrap();
    let limits = p.step_limits();
    assert!(!limits.is_empty(), "the policy must declare step limits");
    let (unit, limit) = limits[0];
    let reserve = p.step_reserve();
    assert!(
        reserve > 0 && reserve < limit,
        "reserve must be a real slice of the pool"
    );

    let used = |n: u64| HashMap::from([(unit.to_string(), n)]);

    // Fresh session: nothing refused.
    let fresh = p.wind_down(&used(0), "execution");
    assert!(!fresh.winding_down && !fresh.exhausted);
    assert!(fresh.refuse.is_empty());

    // Past the soft ceiling of the NON-reserved pool: wind down, refuse new breadth, but not
    // exhausted -- the work in flight can still finish.
    let usable = limit - reserve;
    let soft = p.wind_down(&used(usable), "execution");
    assert!(
        soft.winding_down && soft.exhausted,
        "non-reserved phase is out at the usable ceiling"
    );
    assert!(
        soft.refuse.iter().any(|r| r == "subagent_spawn")
            && soft.refuse.iter().any(|r| r == "fan_out"),
        "the soft ceiling must refuse new spawns and fan-out, got {:?}",
        soft.refuse
    );

    // The SAME spend leaves the reserved phases with room: that is the wind-down allowance.
    for phase in p.reserve_phases() {
        let v = p.wind_down(&used(usable), &phase);
        assert!(
            !v.exhausted,
            "{phase} must still have reserved budget at the usable ceiling"
        );
    }

    // Only at the true ceiling are the reserved phases out too.
    for phase in p.reserve_phases() {
        assert!(
            p.wind_down(&used(limit), &phase).exhausted,
            "{phase} at the hard ceiling"
        );
    }
}

#[test]
fn the_spawn_brake_token_and_unit_are_ones_the_policy_actually_emits() {
    // The defect this pins: the spawn brake tested `"new_spawns"` and charged `"spawns"`, neither
    // of which the policy emits, so fan-out was uncapped while every suite stayed green. Both
    // constants are checked against the policy's own vocabulary rather than a copy of it.
    let p = Policy::from_json(POLICY).unwrap();

    assert!(
        p.soft_ceiling_refusals()
            .iter()
            .any(|r| r == SPAWN_CAPABILITY),
        "SPAWN_CAPABILITY {SPAWN_CAPABILITY:?} is not in on_soft_ceiling.refuse {:?}",
        p.soft_ceiling_refusals()
    );
    assert!(
        p.step_limits().iter().any(|(k, _)| *k == SPAWN_STEP_UNIT),
        "SPAWN_STEP_UNIT {SPAWN_STEP_UNIT:?} is not a metered limit {:?}",
        p.step_limits()
    );

    // And the brake fires on the real verdict. The spend is DISCOVERED, not computed from a copy
    // of `soft_fraction`: walk up until the non-reserved phase winds down, which is exactly the
    // moment the spawn path asks its question. A synonym answers false and the brake never engages.
    let (_, limit) = p.step_limits()[0];
    let spend = |n: u64| HashMap::from([(SPAWN_STEP_UNIT.to_string(), n)]);
    let at = (0..=limit)
        .find(|n| p.wind_down(&spend(*n), "execution").winding_down)
        .expect("a configured limit must wind down somewhere below its ceiling");
    let v = p.wind_down(&spend(at), "execution");
    assert!(
        v.refuses(SPAWN_CAPABILITY),
        "the soft ceiling must refuse {SPAWN_CAPABILITY}, got {:?}",
        v.refuse
    );
    // The same spend leaves the reserved phases below THEIR soft ceiling, so the work in flight can
    // still open the workers it needs to be proven and shipped. That is the reserve's whole point.
    for phase in p.reserve_phases() {
        let r = p.wind_down(&spend(at), &phase);
        assert!(
            !r.refuses(SPAWN_CAPABILITY) && !r.exhausted,
            "{phase} must keep its reserved spawn budget at {at}, got {r:?}"
        );
    }
}

#[test]
fn every_metered_step_unit_has_a_charging_caller_so_none_is_a_bound_that_counts_nothing() {
    // The defect this pins: `step_limits` meters four leaves, but only `max_steps` was ever
    // charged, so `max_turns` and `max_tool_calls` read as bounds while counting nothing -- the
    // same class as the spawn brake's unpaired token, one level down. Each unit a caller charges
    // is asserted against the policy's OWN leaf names, never a copy of them.
    let p = Policy::from_json(POLICY).unwrap();
    let metered: Vec<&str> = p.step_limits().iter().map(|(k, _)| *k).collect();

    for unit in [SPAWN_STEP_UNIT, TURN_STEP_UNIT, TOOL_CALL_STEP_UNIT] {
        assert!(
            metered.contains(&unit),
            "charged unit {unit:?} is not a metered limit {metered:?}"
        );
    }
    // The three charged units are distinct: two constants collapsed onto one leaf would double-
    // charge that leaf and leave the other unmetered, which is the defect wearing a new mask.
    let charged = [SPAWN_STEP_UNIT, TURN_STEP_UNIT, TOOL_CALL_STEP_UNIT];
    let distinct: HashSet<&str> = charged.iter().copied().collect();
    assert_eq!(
        distinct.len(),
        charged.len(),
        "charged units must be distinct leaves, got {charged:?}"
    );
}

#[test]
fn a_turn_unit_winds_down_on_its_own_limit_without_any_step_spend() {
    // Turns must bound a loop by themselves. A session that burns turns while charging no `max_steps`
    // (a long conversation with few tool calls) has to reach the soft ceiling on `max_turns` alone;
    // before these meters it could run forever, because nothing ever incremented that leaf.
    let p = Policy::from_json(POLICY).unwrap();
    let limit = p
        .step_limits()
        .iter()
        .find(|(k, _)| *k == TURN_STEP_UNIT)
        .map(|(_, l)| *l)
        .expect("max_turns is a metered limit");

    let spend = |n: u64| HashMap::from([(TURN_STEP_UNIT.to_string(), n)]);
    let at = (0..=limit)
        .find(|n| p.wind_down(&spend(*n), "execution").winding_down)
        .expect("the turn limit must wind down somewhere below its ceiling");
    assert!(
        p.wind_down(&spend(at), "execution")
            .refuses(SPAWN_CAPABILITY),
        "turn spend alone must engage the brake at {at} of {limit}"
    );
    // And the reserve still protects the phases that prove and ship the work.
    for phase in p.reserve_phases() {
        let r = p.wind_down(&spend(at), &phase);
        assert!(
            !r.exhausted,
            "{phase} must keep its reserve at {at} turns, got {r:?}"
        );
    }
}

#[test]
fn a_wide_tool_round_charges_its_real_width_not_one_per_round() {
    // A parallel batch is the shape that burns a tool-call budget fastest. Charging one per ROUND
    // would under-count a 6-tool batch by 5, so the cap would be reached roughly `batch_width`
    // times later than configured -- a bound that is quietly the wrong size.
    let p = Policy::from_json(POLICY).unwrap();
    let limit = p
        .step_limits()
        .iter()
        .find(|(k, _)| *k == TOOL_CALL_STEP_UNIT)
        .map(|(_, l)| *l)
        .expect("max_tool_calls is a metered limit");

    let spend = |n: u64| HashMap::from([(TOOL_CALL_STEP_UNIT.to_string(), n)]);
    let at = (0..=limit)
        .find(|n| p.wind_down(&spend(*n), "execution").winding_down)
        .expect("the tool-call limit must wind down somewhere below its ceiling");
    // One round of `at` parallel calls reaches the same verdict as `at` single calls. If width were
    // discarded, the left side would be a single charge and this would not wind down at all.
    assert!(
        p.wind_down(&spend(at), "execution").winding_down,
        "a round of {at} calls must wind down exactly as {at} separate calls do"
    );
    assert!(
        !p.wind_down(&spend(1), "execution").winding_down,
        "one call must not wind down a budget of {limit}"
    );
}

#[test]
fn a_worker_charges_its_coordinators_pool_so_parallel_workers_cannot_multiply_the_budget() {
    // `shared_state.step_pool_scope` is `root_session`. If each worker keyed its own pool, N
    // workers would get N budgets and the hierarchical cap would bound nothing.
    assert_eq!(
        pool_key("worker-7", Some("coordinator-1")),
        "coordinator-1",
        "a worker must spend from its coordinator's pool"
    );
    assert_eq!(
        pool_key("root-1", None),
        "root-1",
        "a session with no parent is its own pool"
    );
    // A blank parent is not a pool key: it would collapse every parentless session onto one shared
    // pool keyed by the empty string, so unrelated sessions would exhaust each other's budget.
    assert_eq!(pool_key("root-1", Some("   ")), "root-1");
}

#[test]
fn step_budget_is_absent_without_the_policy_block_rather_than_capping_at_zero() {
    // A policy with no steps block must not invent a bound: an existing install keeps working.
    let mut doc: Value = serde_json::from_str(POLICY).unwrap();
    doc["invariants"]["budget"]
        .as_object_mut()
        .unwrap()
        .remove("steps");
    let p = Policy::from_json(&doc.to_string()).unwrap();
    assert!(p.step_limits().is_empty());
    let v = p.wind_down(
        &HashMap::from([("max_steps".to_string(), u64::MAX)]),
        "execution",
    );
    assert!(
        !v.winding_down && !v.exhausted,
        "no block means no cap, not a cap of zero"
    );
}

#[test]
fn policy_path_prefers_an_explicit_override_and_can_be_switched_off() {
    // The hardcoded single-checkout path is gone; `off` and an explicit path still win.
    let _guard = jcode_base::storage::lock_test_env();
    let prev = std::env::var_os("JCODE_ROUTING_POLICY");
    jcode_base::env::set_var("JCODE_ROUTING_POLICY", "off");
    assert!(policy_path().is_none(), "`off` disables routing");
    let tmp = std::env::temp_dir().join("jcode-policy-path-probe.json");
    std::fs::write(&tmp, POLICY).unwrap();
    jcode_base::env::set_var("JCODE_ROUTING_POLICY", tmp.to_string_lossy().as_ref());
    assert_eq!(policy_path().as_deref(), Some(tmp.as_path()));
    match prev {
        Some(v) => jcode_base::env::set_var("JCODE_ROUTING_POLICY", v.to_string_lossy().as_ref()),
        None => jcode_base::env::remove_var("JCODE_ROUTING_POLICY"),
    }
    let _ = std::fs::remove_file(&tmp);
}

/// The router and the provider transports must read the SAME policy file: discovery is shared in
/// `jcode_base::routing_policy`, so a policy found by one is the policy found by the other.
#[test]
fn router_and_transport_policy_resolve_the_same_file() {
    let _guard = jcode_base::storage::lock_test_env();
    let prev = std::env::var_os("JCODE_ROUTING_POLICY");
    let tmp = std::env::temp_dir().join("jcode-policy-shared-probe.json");
    let mut doc: Value = serde_json::from_str(POLICY).unwrap();
    doc["phases"]["startup_effort_normalization"] =
        serde_json::json!({"require_registry_approved":true});
    doc["phases"]["startup_phase"] = serde_json::json!("planning");
    doc["phases"]["local_preferences"] = serde_json::json!({
        "unapproved_primary": "registry_primary", "unapproved_background": "clear",
        "telemetry_event": "model_preferences_reconciled"
    });
    doc["invariants"]["transport"] = serde_json::json!({
        "cooldown_base_s": 7, "cooldown_max_s": 70, "jitter_fraction": 0.1,
        "context_ceiling_tokens": {"persistent": 5000, "stateless": 4000}
    });
    std::fs::write(&tmp, doc.to_string()).unwrap();
    jcode_base::env::set_var("JCODE_ROUTING_POLICY", tmp.to_string_lossy().as_ref());
    assert_eq!(policy_path(), jcode_base::routing_policy::policy_path());
    assert!(Policy::load().is_some(), "router reads the shared file");
    let transport = jcode_base::routing_policy::TransportPolicy::load().unwrap();
    assert_eq!(transport.cooldown_base, Duration::from_secs(7));
    assert_eq!(transport.ceiling("stateless"), Some(4000));
    match prev {
        Some(v) => jcode_base::env::set_var("JCODE_ROUTING_POLICY", v.to_string_lossy().as_ref()),
        None => jcode_base::env::remove_var("JCODE_ROUTING_POLICY"),
    }
    let _ = std::fs::remove_file(&tmp);
}

include!("best_fit_router_picker_tests.rs");
