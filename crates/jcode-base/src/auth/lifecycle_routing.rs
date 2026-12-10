//! Auto-routing admission uses the same current flagship registry as login selection.
use super::*;

pub fn is_registry_flagship(route: &ModelRoute, routes: &[ModelRoute]) -> bool {
    if !route.available
        || !routes
            .iter()
            .any(|r| r.available && r.model == route.model && r.api_method == route.api_method)
    {
        return false;
    }
    let Some(provider_id) = normalized_auth_provider_id(Some(&route.api_method))
        .or_else(|| normalized_auth_provider_id(Some(&route.provider)))
    else {
        return false;
    };
    let activation = AuthActivationResult {
        provider_id: Some(provider_id.into()),
        ..Default::default()
    };
    let orders = provider_preferred_model_orders(&activation);
    let candidates: Vec<&str> = orders
        .iter()
        .filter_map(|order| order.first().copied())
        .collect();
    if candidates.is_empty() {
        return false;
    }
    ranked_flagship_for_provider(provider_id, &candidates).is_some_and(|model| {
        normalize_model_for_preference(&model) == normalize_model_for_preference(&route.model)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_catalog_entry_cannot_replace_registry_flagship() {
        for provider in &["gemini", "openai", "claude", "copilot"] {
            let activation = AuthActivationResult {
                provider_id: Some((*provider).into()),
                ..Default::default()
            };
            for order in provider_preferred_model_orders(&activation) {
                if let Some(current) = order.first() {
                    let make = |model: &str| ModelRoute {
                        model: model.into(),
                        provider: (*provider).into(),
                        api_method: (*provider).into(),
                        available: true,
                        detail: String::new(),
                        cheapness: None,
                        usage: None,
                    };
                    let mut routes = vec![make(current)];
                    routes.extend(order.iter().skip(1).map(|m| make(m)));
                    assert!(is_registry_flagship(&routes[0], &routes), "{provider}");
                    for old in routes.iter().skip(1).filter(|r| {
                        normalize_model_for_preference(&r.model)
                            != normalize_model_for_preference(current)
                    }) {
                        assert!(
                            !is_registry_flagship(old, &routes),
                            "admitted {}",
                            old.model
                        );
                        assert!(!is_registry_flagship(old, std::slice::from_ref(old)));
                    }
                    break;
                }
            }
        }
    }
}
