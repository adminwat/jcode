use super::*;

impl Agent {
    /// Prepare the static provider prefix while a client is idle. Unlike
    /// `tool_definitions`, this does not pin the tool snapshot or consume the
    /// one-shot late-MCP-discovery check before the first real turn.
    pub(crate) async fn prewarm_provider(&self) {
        if !self.startup_context_ready() {
            return;
        }
        self.provider.set_session_id(&self.session.id);
        if self.session.is_canary {
            self.registry.register_selfdev_tools().await;
        }
        let tools = match &self.locked_tools {
            Some(tools) => tools.clone(),
            None => self.build_filtered_tool_definitions().await,
        };
        let prompt = self.build_system_prompt_split(None);
        self.provider.prewarm(&tools, &prompt.static_part).await;
    }

    /// Speculatively prewarm the provider while a newly created session is idle.
    ///
    /// This deliberately bypasses `tool_definitions`, whose cache lock is only
    /// appropriate once an actual turn starts. Late MCP registration or user
    /// customization can therefore still change the foreground tool snapshot;
    /// the provider is responsible for discarding an incompatible warmup.
    pub(crate) async fn prewarm_provider_idle(&self) {
        if !self.startup_context_ready() {
            return;
        }
        self.provider.set_session_id(&self.session.id);
        let tools = self.tool_definitions_for_debug().await;
        let split_prompt = self.build_system_prompt_split(None);
        self.provider
            .prewarm(&tools, &split_prompt.static_part)
            .await;
    }
}
