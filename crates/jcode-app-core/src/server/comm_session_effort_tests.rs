#[test]
fn swarm_spawn_effort_prefers_explicit_then_config_pin_then_inherit() {
    use super::super::resolve_swarm_spawn_effort;

    // Explicit spawn argument wins over the config pin (#1165).
    assert_eq!(
        resolve_swarm_spawn_effort(Some("low"), Some("medium"), None, None),
        Some("low".to_string())
    );
    // A missing or blank spawn argument falls back to `agents.swarm_effort`.
    assert_eq!(
        resolve_swarm_spawn_effort(None, Some("medium"), None, None),
        Some("medium".to_string())
    );
    assert_eq!(
        resolve_swarm_spawn_effort(Some("  "), Some(" medium "), None, None),
        Some("medium".to_string())
    );
    // With neither, and no task text for the policy to classify, workers default to low effort.
    assert_eq!(
        resolve_swarm_spawn_effort(None, None, None, None),
        Some("low".to_string())
    );
    assert_eq!(
        resolve_swarm_spawn_effort(Some(""), Some(""), None, None),
        Some("low".to_string())
    );
}

/// The policy layer sits BELOW both explicit inputs and ABOVE the floor. Routing is switched off
/// here so the case is about precedence rather than about whichever policy the host carries: with
/// no policy reachable, a task string must still land on the documented floor instead of an
/// invented level.
#[test]
fn policy_phase_effort_sits_below_explicit_inputs_and_above_the_floor() {
    use super::super::resolve_swarm_spawn_effort;

    // `off` is the policy's own documented kill switch, so this pins PRECEDENCE rather than
    // whichever routing-policy.json the host happens to carry. Restored below.
    let prev = std::env::var_os("JCODE_ROUTING_POLICY");
    unsafe { std::env::set_var("JCODE_ROUTING_POLICY", "off") };

    // Explicit inputs still win even when a task is supplied.
    assert_eq!(
        resolve_swarm_spawn_effort(Some("high"), None, Some("plan the architecture"), None),
        Some("high".to_string())
    );
    assert_eq!(
        resolve_swarm_spawn_effort(None, Some("medium"), Some("plan the architecture"), None),
        Some("medium".to_string())
    );
    // No policy reachable: the documented floor, never a guess.
    assert_eq!(
        resolve_swarm_spawn_effort(None, None, Some("plan the architecture"), None),
        Some("low".to_string())
    );

    match prev {
        Some(v) => unsafe { std::env::set_var("JCODE_ROUTING_POLICY", v) },
        None => unsafe { std::env::remove_var("JCODE_ROUTING_POLICY") },
    }
}

#[test]
fn per_call_auto_spawn_mode_defers_to_configured_mode() {
    use super::super::resolve_swarm_spawn_mode;
    use crate::config::SwarmSpawnMode::{Auto, Headless, Inline, Visible};

    // A model passing `auto` must not override an inline config with a
    // visible-terminal attempt (workers opened outside VS Code).
    assert_eq!(resolve_swarm_spawn_mode(Some(Auto), Inline), Inline);
    assert_eq!(resolve_swarm_spawn_mode(Some(Auto), Headless), Headless);
    assert_eq!(resolve_swarm_spawn_mode(None, Inline), Inline);
    // A configured `auto` keeps its visible-then-headless behavior.
    assert_eq!(resolve_swarm_spawn_mode(Some(Auto), Auto), Auto);
    assert_eq!(resolve_swarm_spawn_mode(None, Auto), Auto);
    // Explicit concrete modes still win over config.
    assert_eq!(resolve_swarm_spawn_mode(Some(Visible), Inline), Visible);
    assert_eq!(resolve_swarm_spawn_mode(Some(Headless), Visible), Headless);
    assert_eq!(resolve_swarm_spawn_mode(Some(Inline), Visible), Inline);
}

#[test]
fn spawn_quota_consumer_lowers_reported_quota_but_not_unknown() {
    use super::super::resolve_swarm_spawn_effort;
    use crate::server::turn_failover::best_fit_router::QuotaFixture;
    let fixture = QuotaFixture::new();
    let effort =
        |method| resolve_swarm_spawn_effort(None, None, Some("plan the architecture"), method);
    assert_eq!(effort(None).as_deref(), Some("high"));
    assert_eq!(
        effort(Some("claude-oauth@spawn-quota-consumer")).as_deref(),
        Some("high")
    );
    fixture.report("spawn-quota-consumer", "0.99", "0.1");
    assert_eq!(
        effort(Some("claude-oauth@spawn-quota-consumer")).as_deref(),
        Some("medium")
    );
    assert_eq!(
        effort(Some("claude-oauth@different-account")).as_deref(),
        Some("high")
    );
    assert_eq!(
        effort(Some("openai-oauth@spawn-quota-consumer")).as_deref(),
        Some("high")
    );
    assert_eq!(effort(Some("claude-api")).as_deref(), Some("high"));
    assert_eq!(
        resolve_swarm_spawn_effort(
            Some("high"),
            None,
            Some("plan the architecture"),
            Some("claude-oauth@spawn-quota-consumer")
        )
        .as_deref(),
        Some("high")
    );
    fixture.report("spawn-quota-consumer", "0.1", "0.1");
    assert_eq!(
        effort(Some("claude-oauth@spawn-quota-consumer")).as_deref(),
        Some("high")
    );
}
