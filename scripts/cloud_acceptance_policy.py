"""Strict isolated policy projection shared by cloud acceptance clients."""
import json
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def native_catalog_model():
    # Project the same registry constant compiled into the native provider.
    registry = ROOT / "crates/jcode-provider-core/src/models.rs"
    models = re.findall(r'^pub const DEFAULT_OPENAI_MODEL: &str = "([^"\n]+)";',
                        registry.read_text(), re.MULTILINE)
    if len(models) != 1 or not models[0].strip():
        raise ValueError("native model registry requires exactly one primary model")
    return models[0]


def provision(home):
    home = Path(home)
    policy = json.loads((ROOT / "crates/jcode-app-core/src/server/best_fit_router_fixture.json").read_text())
    directive = json.loads((ROOT / "tests/fixtures/directive-policy.json").read_text())
    policy.setdefault("invariants", {}).update(directive["invariants"])
    policy["invariants"]["dynamic_model_registry"]["require_authenticated"] = True
    policy["phases"].update({
        "startup_phase": "planning",
        "startup_effort_normalization": {"require_registry_approved": True},
        "local_preferences": {
            "unapproved_primary": "registry_primary", "unapproved_background": "clear",
            "telemetry_event": "model_preferences_reconciled",
        },
    })
    (home / "routing-policy.json").write_text(json.dumps(policy))
    return policy


def native_model(binary, env, destination_homes=()):
    # Catalog discovery alone has no session to admit. Every real turn uses the
    # strict policy above, including startup flagship and credential admission.
    catalog = subprocess.run(
        [str(binary), "--no-update", "--no-selfdev", "--provider", "openai-api",
         "model", "list", "--json"],
        env=dict(env, JCODE_ROUTING_POLICY="off"), check=True,
        capture_output=True, text=True, timeout=30,
    )
    routes = json.loads(catalog.stdout)["routes"]
    route = next((route for route in routes if route.get("available") is True), {})
    model = route.get("model")
    if not isinstance(model, str) or not model.strip():
        raise ValueError("native provider catalog returned no primary model")
    profile = route.get("api_method")
    if not isinstance(profile, str) or not profile.strip():
        raise ValueError("native provider catalog returned no credential profile")
    provider = route.get("provider")
    if not isinstance(provider, str) or not provider.strip():
        raise ValueError("native provider catalog returned no provider identity")
    # Billing admission compares the exact catalog API identity, not provider name.
    config = f'[providers.{json.dumps(profile)}]\nmetered_approved = true\n'
    for home in (env["JCODE_HOME"], *destination_homes):
        home = Path(home)
        policy = provision(home)
        # Only this isolated fake-provider fixture grants test admission.
        template = next(row for row in policy["models"]
                        if row["approved"] and not row["deprecated"])
        policy["models"] = [dict(template, provider=provider, model=model)]
        (home / "routing-policy.json").write_text(json.dumps(policy))
        (home / "config.toml").write_text(config)
    return model


if __name__ == "__main__":
    for home in sys.argv[1:]:
        provision(home)
