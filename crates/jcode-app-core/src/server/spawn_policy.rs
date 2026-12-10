use super::*;

/// Effort for one spawned worker, in the documented precedence order: explicit request, then
/// `agents.swarm_effort`, then the routing policy's effort for the PHASE this worker's task falls
/// in, then the floor below.
///
/// The policy layer is what makes the effort follow the work: before it, a worker planning an
/// architecture and a worker running a formatter both got the same single config pin (or the floor),
/// and the policy's `phases` block had no reader at all on the spawn path. `task` is the worker's
/// own task text, which is what the policy classifies.
pub(in crate::server) fn resolve_swarm_spawn_effort(
    requested_effort: Option<&str>,
    configured_swarm_effort: Option<&str>,
    task: Option<&str>,
    route_api_method: Option<&str>,
) -> Option<String> {
    let clean = |effort: Option<&str>| {
        effort
            .map(str::trim)
            .filter(|effort| !effort.is_empty())
            .map(str::to_string)
    };
    clean(requested_effort)
        .or_else(|| clean(configured_swarm_effort))
        .or_else(|| policy_phase_effort(task?, route_api_method))
        .or_else(|| Some(DEFAULT_SWARM_WORKER_EFFORT.to_string()))
}

/// The routing policy's effort for the phase `task` classifies into.
///
/// `None` when no policy is reachable, so an absent policy keeps the documented floor rather than
/// inventing a level. The quota step-down runs through the same call: `remaining` carries one entry
/// per window the live route reports, and `effort_for` treats an absent window as NOT spent, so
/// missing or unreported windows step nothing down.
fn policy_phase_effort(task: &str, route_api_method: Option<&str>) -> Option<String> {
    let policy = crate::server::turn_failover::best_fit_router::Policy::load()?;
    let remaining = match route_api_method {
        Some(method) => crate::server::turn_failover::best_fit_router::account_remaining_quota(
            method,
            jcode_provider_core::oauth_account_label(method),
        ),
        // No selected route means no reported quota, not an exhausted account.
        None => std::collections::HashMap::new(),
    };
    policy.effort_for(&policy.classify_phase(task), &remaining)
}

/// Reasoning effort for spawned swarm workers when neither the request nor
/// `agents.swarm_effort` sets one.
pub(in crate::server) const DEFAULT_SWARM_WORKER_EFFORT: &str = "low";

/// Spawn mode for one swarm spawn. An explicit per-call mode wins, except
/// `auto`: a model passing `auto` expresses no preference, so the user's
/// configured `agents.swarm_spawn_mode` (inline by default) decides. Without
/// this, `auto` tried a visible window first and, from terminals jcode cannot
/// target (VS Code, Cursor), opened a separate terminal app instead of the
/// inline gallery the user configured. Configuring `auto` still works.
pub(in crate::server) fn resolve_swarm_spawn_mode(
    requested: Option<SwarmSpawnMode>,
    configured: SwarmSpawnMode,
) -> SwarmSpawnMode {
    match requested {
        Some(SwarmSpawnMode::Auto) | None => configured,
        Some(mode) => mode,
    }
}

pub(in crate::server) fn is_inherit_sentinel(model: &str) -> bool {
    let trimmed = model.trim();
    trimmed.eq_ignore_ascii_case("inherit") || trimmed.eq_ignore_ascii_case("coordinator")
}

/// Selection that inherits the coordinator's model, provider key, and route.
pub(super) fn inherit_coordinator_selection(
    coordinator: &CoordinatorSpawnIdentity,
) -> SwarmSpawnSelection {
    SwarmSpawnSelection {
        model: coordinator.model.clone(),
        provider_key: coordinator
            .provider_key
            .clone()
            .or_else(|| provider_key_for_spawn_model(coordinator.model.as_deref(), None)),
        route_api_method: coordinator.route_api_method.clone(),
    }
}

/// One line recording how a spawn's model, route and effort were resolved.
///
/// Lives beside the resolution it describes: the caller already carries ten locals for this and
/// nothing else reads them. `requested` is (model, effort, configured effort, configured model),
/// `spawned` is the resolved (model, provider key, route).
pub(super) fn log_spawn_resolution(
    requested: (Option<&str>, Option<&str>, Option<&str>, Option<&str>),
    coordinator: &CoordinatorSpawnIdentity,
    spawned: (&Option<String>, &Option<String>, &Option<String>),
) {
    crate::logging::info(&format!(
        "Swarm spawn model resolution: requested_model={:?} requested_effort={:?} \
         configured_swarm_effort={:?} configured_swarm_model={:?} coordinator_model={:?} \
         coordinator_provider_key={:?} coordinator_route={:?} -> spawn_model={:?} \
         spawn_provider_key={:?} spawn_route={:?}",
        requested.0,
        requested.1,
        requested.2,
        requested.3,
        coordinator.model,
        coordinator.provider_key,
        coordinator.route_api_method,
        spawned.0,
        spawned.1,
        spawned.2,
    ));
}
