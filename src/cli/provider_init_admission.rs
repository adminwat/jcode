use super::*;

pub async fn init_provider(
    choice: &ProviderChoice,
    model: Option<&str>,
) -> Result<Arc<dyn provider::Provider>> {
    init_provider_with_options(choice, model, true, true, false).await
}

/// Provider init for one-shot `jcode run`. Unlike interactive startup, a
/// requested model that cannot be applied is an error: silently answering
/// with a different model is worse than failing for a scripted run.
pub async fn init_provider_for_run(
    choice: &ProviderChoice,
    model: Option<&str>,
    allow_login_bootstrap: bool,
) -> Result<Arc<dyn provider::Provider>> {
    init_provider_with_model_policy(
        choice,
        model,
        false,
        allow_login_bootstrap,
        false,
        ModelAdmission::Strict,
    )
    .await
}

/// A daemon must expose account and sign-in APIs before credentials exist.
/// Only auto-detection defers authentication; explicit provider errors remain fatal.
pub async fn init_provider_for_serve(
    choice: &ProviderChoice,
    model: Option<&str>,
) -> Result<Arc<dyn provider::Provider>> {
    init_provider_with_options(choice, model, true, false, true).await
}

pub async fn init_provider_quiet(
    choice: &ProviderChoice,
    model: Option<&str>,
) -> Result<Arc<dyn provider::Provider>> {
    init_provider_with_options(choice, model, false, true, false).await
}

/// Discovery must work before a registry exists. This runtime is never used to dispatch a turn.
pub async fn init_provider_for_catalog(
    choice: &ProviderChoice,
    model: Option<&str>,
) -> Result<Arc<dyn provider::Provider>> {
    init_provider_with_model_policy(choice, model, false, false, false, ModelAdmission::Catalog)
        .await
}

pub async fn init_provider_for_validation(
    choice: &ProviderChoice,
    model: Option<&str>,
) -> Result<Arc<dyn provider::Provider>> {
    init_provider_with_options(choice, model, false, false, false).await
}

#[allow(deprecated)]
pub(super) async fn init_provider_with_options(
    choice: &ProviderChoice,
    model: Option<&str>,
    show_init_messages: bool,
    allow_login_bootstrap: bool,
    allow_deferred_auth: bool,
) -> Result<Arc<dyn provider::Provider>> {
    init_provider_with_model_policy(
        choice,
        model,
        show_init_messages,
        allow_login_bootstrap,
        allow_deferred_auth,
        ModelAdmission::Lenient,
    )
    .await
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ModelAdmission {
    Lenient,
    Strict,
    Catalog,
}
