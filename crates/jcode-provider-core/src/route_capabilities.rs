use crate::{ModelRoute, Provider, RouteSelection};

impl ModelRoute {
    /// Resolve against an isolated target runtime, never the current model's ladder.
    pub fn supported_effort_levels(&self, provider: &dyn Provider) -> anyhow::Result<Vec<String>> {
        anyhow::ensure!(self.available, "route is unavailable: {}", self.model);
        let target = provider.fork();
        target.set_route_selection(&RouteSelection::from_model_route(self))?;
        Ok(target
            .available_efforts()
            .into_iter()
            .map(str::to_owned)
            .collect())
    }

    /// Missing capabilities remain null on the wire and cannot be mistaken for no tiers.
    pub fn with_effort_capabilities(
        &self,
        provider: &dyn Provider,
    ) -> anyhow::Result<serde_json::Value> {
        let mut metadata = serde_json::to_value(self)?;
        match self.supported_effort_levels(provider) {
            Ok(levels) => metadata["supported_effort_levels"] = serde_json::to_value(levels)?,
            Err(error) => {
                metadata["supported_effort_levels"] = serde_json::Value::Null;
                metadata["capability_error"] = serde_json::Value::String(error.to_string());
            }
        }
        Ok(metadata)
    }
}
