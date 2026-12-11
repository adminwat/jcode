use super::{Arc, ModelCatalogRefreshSummary, ModelCatalogSnapshot, Provider, ServerEvent};

pub(super) fn available_models_snapshot_from_provider(
    provider: &Arc<dyn Provider>,
) -> ModelCatalogSnapshot {
    let mut snapshot = ModelCatalogSnapshot::from_provider(provider.as_ref());
    super::super::model_refresh::gate_catalog(&mut snapshot);
    crate::model_usage::enrich_routes(&mut snapshot.model_routes);
    snapshot.picker_policy =
        match super::super::model_refresh::picker_startup_priority(&snapshot.model_routes) {
            Ok(policy) => Some(policy),
            Err(error) => {
                crate::logging::warn(&format!("Provider catalog picker policy rejected: {error}"));
                None
            }
        };
    snapshot
}

pub(super) fn available_models_snapshot_into_event(snapshot: ModelCatalogSnapshot) -> ServerEvent {
    ServerEvent::AvailableModelsUpdated {
        provider_name: snapshot.provider_name,
        provider_model: snapshot.provider_model,
        available_models: snapshot.available_models,
        available_model_routes: snapshot.model_routes,
        picker_policy: snapshot.picker_policy,
    }
}

pub(super) fn format_auth_catalog_refresh_complete(
    provider_name: Option<&str>,
    provider_model: Option<&str>,
    summary: &ModelCatalogRefreshSummary,
    has_warning: bool,
) -> String {
    let provider_label = provider_name.unwrap_or("provider");
    let title = provider_model
        .map(|model| format!("**Model ready:** `{model}`"))
        .unwrap_or_else(|| "**Model access refreshed**".to_string());
    let changed = summary.models_added > 0
        || summary.models_removed > 0
        || summary.routes_added > 0
        || summary.routes_removed > 0
        || summary.routes_changed > 0;
    let catalog_status = if has_warning {
        if changed {
            format!("{provider_label} catalog changed; some routes missing. Use `/model`.")
        } else {
            format!("{provider_label} catalog unchanged; some routes missing. Use `/model`.")
        }
    } else if changed {
        format!(
            "{provider_label} catalog changed: models +{}/-{}, routes +{}/-{}/~{}. Use `/model`.",
            summary.models_added,
            summary.models_removed,
            summary.routes_added,
            summary.routes_removed,
            summary.routes_changed,
        )
    } else {
        format!(
            "{provider_label} catalog unchanged: {} models, {} routes. Use `/model`.",
            summary.model_count_after, summary.route_count_after,
        )
    };
    format!("{title}\n{catalog_status}")
}
