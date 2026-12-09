pub(super) fn models_cache_path() -> Option<std::path::PathBuf> {
    crate::storage::jcode_dir()
        .ok()
        .map(|d| d.join("models-cache.json"))
}

/// An absent policy bound disables refresh rather than inventing a cadence.
pub(super) fn models_cache_stale() -> bool {
    let Some(ttl) = crate::server::picker_refresh_ttl() else {
        return false;
    };
    models_cache_path()
        .and_then(|p| std::fs::metadata(p).ok()?.modified().ok())
        .and_then(|t| t.elapsed().ok())
        .is_none_or(|age| age > ttl)
}
