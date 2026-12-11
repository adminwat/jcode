//! Refresh live catalogs even when a session stays attached for days.

use crate::bus::Bus;
use crate::provider::Provider;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Duration;

/// Live policy bound on picker freshness; absent when the policy does not bound it.
pub fn picker_refresh_ttl() -> Option<Duration> {
    super::turn_failover::best_fit_router::Policy::load()?.picker_refresh_ttl()
}

pub(super) fn gate_catalog(snapshot: &mut jcode_provider_core::ModelCatalogSnapshot) {
    let policy = super::turn_failover::best_fit_router::Policy::load();
    snapshot.model_routes.retain(|route| {
        policy
            .as_ref()
            .is_some_and(|policy| policy.registry_approved(route))
    });
    snapshot.available_models.retain(|model| {
        snapshot
            .model_routes
            .iter()
            .any(|route| &route.model == model)
    });
}

pub fn picker_startup_priority(
    routes: &[crate::provider::ModelRoute],
) -> Result<jcode_provider_core::ModelPickerPolicy, String> {
    use super::turn_failover::best_fit_router::{Policy, approved_profiles};
    let policy = Policy::load().ok_or("missing or invalid routing policy")?;
    let (tier, effort) = policy.picker_startup_contract()?;
    // Catalog availability is authoritative here; opening a picker must not probe networks.
    let ranked = policy.rank(
        tier,
        routes,
        &approved_profiles(),
        0,
        &Vec::new(),
        &HashSet::new(),
        &|_| true,
    );
    let ranked_routes = ranked
        .into_iter()
        .map(|(route, _)| {
            (
                route.model.clone(),
                route.provider.clone(),
                route.api_method.clone(),
            )
        })
        .collect();
    Ok(jcode_provider_core::ModelPickerPolicy {
        effort: effort.to_owned(),
        ranked_routes,
    })
}

/// Reconcile persisted preferences before any managed startup selects a model.
pub fn reconcile_startup_provider(
    provider: &dyn Provider,
    requested: Option<&str>,
) -> anyhow::Result<()> {
    use super::turn_failover::best_fit_router::Policy;
    use crate::provider::RouteSelection;
    let policy =
        Policy::load().ok_or_else(|| anyhow::anyhow!("missing or invalid routing policy"))?;
    let event = policy.reconciliation_event().map_err(anyhow::Error::msg)?;
    let routes = provider.model_routes();
    let priority = picker_startup_priority(&routes).map_err(anyhow::Error::msg)?;
    let approved: Vec<_> = routes
        .iter()
        .filter(|route| policy.registry_approved(route))
        .collect();
    let matches = |route: &&crate::provider::ModelRoute, model: &str| {
        route.model == model || RouteSelection::from_model_route(route).routed_model_spec() == model
    };
    let primary = priority
        .ranked_routes
        .first()
        .and_then(|(model, provider, method)| {
            approved.iter().copied().find(|route| {
                &route.model == model && &route.provider == provider && &route.api_method == method
            })
        })
        .ok_or_else(|| anyhow::anyhow!("registry has no approved primary route"))?;
    let current = provider.model();
    let selected = if let Some(requested) = requested {
        approved
            .iter()
            .copied()
            .find(|route| matches(route, requested))
            .ok_or_else(|| {
                anyhow::anyhow!("requested model is not registry approved: {requested}")
            })?
    } else {
        approved
            .iter()
            .copied()
            .find(|route| matches(route, &current))
            .unwrap_or(primary)
    };
    let primary_spec = RouteSelection::from_model_route(primary).routed_model_spec();
    let changed = crate::config::Config::reconcile_model_preferences(
        &primary_spec,
        &primary.provider,
        |model| approved.iter().any(|route| matches(route, model)),
    )?;
    if requested.is_some() || !matches(&selected, &current) {
        provider.set_route_selection(&RouteSelection::from_model_route(selected))?;
    }
    if !changed.is_empty() || current != selected.model {
        crate::routing_policy::telemetry(
            "routing",
            serde_json::json!({
                "event": event, "fields": changed,
                "previous_model": current, "model": selected.model,
            }),
        );
    }
    Ok(())
}

pub(super) fn picker_policy_revision() -> (Option<String>, Vec<String>) {
    use super::turn_failover::best_fit_router::{approved_profiles, policy_path};
    let mut approved: Vec<_> = approved_profiles().into_iter().collect();
    approved.sort();
    (
        policy_path().and_then(|path| match std::fs::read_to_string(path) {
            Ok(policy) => Some(policy),
            Err(error) => {
                crate::logging::warn(&format!("Picker policy revision unavailable: {error}"));
                None
            }
        }),
        approved,
    )
}

const REFRESH_INTERVAL: Duration = Duration::from_secs(30 * 60);
const REFRESH_TIMEOUT: Duration = Duration::from_secs(2 * 60);

// Pointer identity keeps separate accounts/endpoints independent while repeated
// attaches to the same runtime cannot create duplicate polling loops.
static WATCHED: LazyLock<Mutex<HashMap<usize, Weak<dyn Provider>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) fn ensure_periodic_refresh(provider: &Arc<dyn Provider>) -> bool {
    let key = Arc::as_ptr(provider) as *const () as usize;
    let weak = Arc::downgrade(provider);
    {
        let mut watched = WATCHED.lock().unwrap_or_else(|error| error.into_inner());
        watched.retain(|_, provider| provider.strong_count() > 0);
        if watched.contains_key(&key) {
            return false;
        }
        watched.insert(key, weak.clone());
    }
    tokio::spawn(async move {
        refresh_periodically(weak.clone()).await;
        let mut watched = WATCHED.lock().unwrap_or_else(|error| error.into_inner());
        // An allocator may reuse an expired provider's address before its old
        // timer wakes. Never remove a new runtime's registration in that case.
        if watched
            .get(&key)
            .is_some_and(|entry| Weak::ptr_eq(entry, &weak))
        {
            watched.remove(&key);
        }
    });
    true
}

async fn refresh_periodically(provider: Weak<dyn Provider>) {
    // Attach-time prefetch handles the initial load. Do not immediately issue
    // another full fanout or turn missed ticks after suspend into a request burst.
    let mut ticks = tokio::time::interval_at(
        tokio::time::Instant::now() + REFRESH_INTERVAL,
        REFRESH_INTERVAL,
    );
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        let Some(provider) = provider.upgrade() else {
            break;
        };
        let result = tokio::time::timeout(REFRESH_TIMEOUT, provider.refresh_model_catalog()).await;
        match result {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => crate::logging::debug(&format!(
                "Periodic {} model catalog refresh failed: {error}",
                provider.name()
            )),
            Err(_) => crate::logging::debug(&format!(
                "Periodic {} model catalog refresh timed out",
                provider.name()
            )),
        }
        // Fanout may have refreshed some endpoints before another failed or
        // timed out. Publish partial discoveries as well as complete success.
        Bus::global().publish_models_updated();
    }
}

#[cfg(test)]
#[path = "model_refresh_startup_tests.rs"]
mod startup_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Probe {
        calls: AtomicUsize,
        hangs: bool,
    }

    #[async_trait::async_trait]
    impl Provider for Probe {
        async fn complete(
            &self,
            _: &[crate::message::Message],
            _: &[crate::message::ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> anyhow::Result<crate::provider::EventStream> {
            unreachable!("model discovery must not send a chat prompt")
        }
        fn name(&self) -> &str {
            "periodic-discovery-probe"
        }
        fn model(&self) -> String {
            "offline-fallback".into()
        }
        fn fork(&self) -> Arc<dyn Provider> {
            unreachable!()
        }
        async fn prefetch_models(&self) -> anyhow::Result<()> {
            panic!("periodic refresh must bypass fresh prefetch caches")
        }
        async fn refresh_model_catalog(
            &self,
        ) -> anyhow::Result<jcode_provider_core::ModelCatalogRefreshSummary> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.hangs {
                std::future::pending::<()>().await;
            }
            anyhow::bail!("temporary catalog outage")
        }
    }

    #[tokio::test(start_paused = true)]
    async fn periodic_model_refresh_runs_every_half_hour_and_deduplicates_attaches() {
        let probe = Arc::new(Probe {
            calls: AtomicUsize::new(0),
            hangs: false,
        });
        let provider: Arc<dyn Provider> = probe.clone();
        assert!(ensure_periodic_refresh(&provider));
        assert!(!ensure_periodic_refresh(&provider));
        tokio::task::yield_now().await;
        assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
        for expected in 1..=2 {
            tokio::time::advance(REFRESH_INTERVAL).await;
            tokio::task::yield_now().await;
            assert_eq!(probe.calls.load(Ordering::SeqCst), expected);
        }
        // Repeated failures do not kill the timer, and the timer does not keep
        // a closed session/provider alive just to poll its catalog.
        let weak = Arc::downgrade(&provider);
        drop(provider);
        drop(probe);
        assert_eq!(weak.strong_count(), 0);
        tokio::time::advance(REFRESH_INTERVAL).await;
        tokio::task::yield_now().await;
    }

    #[tokio::test(start_paused = true)]
    async fn periodic_model_refresh_recovers_from_a_hung_catalog_request() {
        let probe = Arc::new(Probe {
            calls: AtomicUsize::new(0),
            hangs: true,
        });
        let provider: Arc<dyn Provider> = probe.clone();
        let task = tokio::spawn(refresh_periodically(Arc::downgrade(&provider)));
        tokio::task::yield_now().await;
        tokio::time::advance(REFRESH_INTERVAL).await;
        tokio::task::yield_now().await;
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
        tokio::time::advance(REFRESH_TIMEOUT).await;
        tokio::task::yield_now().await;
        tokio::time::advance(REFRESH_INTERVAL).await;
        tokio::task::yield_now().await;
        assert_eq!(probe.calls.load(Ordering::SeqCst), 2);
        task.abort();
    }
}
