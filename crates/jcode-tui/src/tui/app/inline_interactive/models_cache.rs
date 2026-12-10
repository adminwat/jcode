use super::*;

impl App {
    pub(in crate::tui::app) fn remote_model_catalog_snapshot(
        &self,
    ) -> jcode_provider_core::ModelCatalogSnapshot {
        jcode_provider_core::ModelCatalogSnapshot {
            picker_policy: self.remote_picker_policy.clone(),
            ..jcode_provider_core::ModelCatalogSnapshot::new(
                self.remote_provider_name.clone(),
                self.remote_provider_model.clone(),
                self.remote_available_entries.clone(),
                self.remote_model_options.clone(),
            )
        }
    }
}

pub(super) fn models_cache_path() -> Option<std::path::PathBuf> {
    match crate::storage::jcode_dir() {
        Ok(dir) => Some(dir.join("models-cache.json")),
        Err(error) => {
            crate::logging::warn(&format!("Model cache directory unavailable: {error}"));
            None
        }
    }
}

/// An absent policy bound disables refresh rather than inventing a cadence.
pub(super) fn models_cache_stale() -> bool {
    let Some(ttl) = crate::server::picker_refresh_ttl() else {
        return false;
    };
    let Some(path) = models_cache_path() else {
        return true;
    };
    let modified = match std::fs::metadata(path).and_then(|metadata| metadata.modified()) {
        Ok(modified) => modified,
        Err(error) => {
            crate::logging::debug(&format!("Model cache timestamp unavailable: {error}"));
            return true;
        }
    };
    match modified.elapsed() {
        Ok(age) => age > ttl,
        Err(error) => {
            crate::logging::warn(&format!("Model cache timestamp is in the future: {error}"));
            true
        }
    }
}
