pub(super) fn write(home: &std::path::Path) -> anyhow::Result<()> {
    let mut policy: serde_json::Value = serde_json::from_str(include_str!(
        "../../../crates/jcode-app-core/src/server/best_fit_router_fixture.json"
    ))?;
    let directive: serde_json::Value =
        serde_json::from_str(include_str!("../../fixtures/directive-policy.json"))?;
    policy["invariants"]["directive"] = directive["invariants"]["directive"].clone();
    policy["phases"]["startup_phase"] = serde_json::json!("planning");
    policy["phases"]["startup_effort_normalization"] =
        serde_json::json!({"require_registry_approved": true});
    policy["phases"]["local_preferences"] = serde_json::json!({
        "unapproved_primary": "registry_primary", "unapproved_background": "clear",
        "telemetry_event": "model_preferences_reconciled"
    });
    std::fs::write(
        home.join("routing-policy.json"),
        serde_json::to_vec(&policy)?,
    )?;
    Ok(())
}
