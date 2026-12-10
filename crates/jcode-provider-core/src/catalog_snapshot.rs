use crate::{ModelRoute, Provider};
use serde::{Deserialize, Serialize};

/// Canonical snapshot of a provider's model catalog at a point in time.
///
/// This is the local contract shared by server-side providers, remote clients,
/// and persisted remote catalog caches. The websocket wire format may still
/// flatten these fields for backwards compatibility, but internal code should
/// pass catalog state as this single value instead of loose parallel vectors.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelCatalogSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_routes: Vec<ModelRoute>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "ModelPickerPolicy::deserialize_optional"
    )]
    pub picker_policy: Option<ModelPickerPolicy>,
}

impl ModelCatalogSnapshot {
    pub fn new(
        provider_name: Option<String>,
        provider_model: Option<String>,
        available_models: Vec<String>,
        model_routes: Vec<ModelRoute>,
    ) -> Self {
        Self {
            provider_name,
            provider_model,
            available_models,
            model_routes,
            picker_policy: None,
        }
    }

    pub fn from_provider(provider: &dyn Provider) -> Self {
        provider.model_catalog_snapshot()
    }

    pub fn has_routes(&self) -> bool {
        !self.model_routes.is_empty()
    }
}

/// Server-resolved startup ordering. Clients must not consult a local policy.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelPickerPolicy {
    pub effort: String,
    pub ranked_routes: Vec<(String, String, String)>,
}

impl ModelPickerPolicy {
    pub fn is_valid(&self) -> bool {
        let mut seen = std::collections::HashSet::new();
        !self.effort.trim().is_empty()
            && !self.effort.chars().any(char::is_control)
            && self.ranked_routes.iter().all(|route| {
                [&route.0, &route.1, &route.2]
                    .iter()
                    .all(|value| !value.trim().is_empty() && !value.chars().any(char::is_control))
                    && seen.insert(route)
            })
    }

    /// Invalid policy must revoke ordering, not discard the catalog update.
    pub fn deserialize_optional<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Self>, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        if value.is_null() {
            return Ok(None);
        }
        match serde_json::from_value::<Self>(value) {
            Ok(policy) if policy.is_valid() => Ok(Some(policy)),
            Ok(_) => {
                jcode_logging::warn("Picker policy metadata failed structural validation");
                Ok(None)
            }
            Err(_) => {
                jcode_logging::warn("Picker policy metadata failed schema validation");
                Ok(None)
            }
        }
    }
}
