"""Exercise the actual authenticated routing smoke command with synthetic executable responses."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


class PaidSmoke(unittest.TestCase):
    def run_smoke(self, output, error="", status=0):
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / "fixture-provider"
            binary.write_text(
                "#!/usr/bin/env python3\nimport sys\n"
                "assert sys.argv[1:] == ['run', '--tool-profile', 'none', '--quiet', "
                "'--no-update', '--no-selfdev', 'Reply with exactly AUTHENTICATED_ROUTING_SMOKE_OK']\n"
                f"sys.stdout.write({output!r})\nsys.stderr.write({error!r})\nsys.exit({status})\n"
            )
            binary.chmod(0o700)
            return subprocess.run(
                ["bash", str(Path(__file__).resolve().parents[1] / "scripts/real_provider_smoke.sh")],
                env={**os.environ, "JCODE_BIN": str(binary)},
                capture_output=True, text=True, timeout=10,
            )

    def test_accepts_exact_response_without_warnings(self):
        result = self.run_smoke("AUTHENTICATED_ROUTING_SMOKE_OK\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "AUTHENTICATED_ROUTING_SMOKE_OK (stderr=0)\n")

    def test_rejects_warning_even_with_correct_response(self):
        self.assertNotEqual(self.run_smoke("AUTHENTICATED_ROUTING_SMOKE_OK", "warning\n").returncode, 0)

    def test_rejects_unexpected_response(self):
        self.assertNotEqual(self.run_smoke("fallback response").returncode, 0)

    def test_preserves_provider_failure(self):
        self.assertEqual(self.run_smoke("", "rate limited", 7).returncode, 7)


    def test_routing_policy_has_ranking_weights(self):
        import json
        policy_path = Path.home() / ".jcode/routing-policy.json"
        if not policy_path.exists():
            return
        policy = json.loads(policy_path.read_text())
        weights = policy.get("invariants", {}).get("dynamic_model_registry", {}).get("ranking_weights", {})
        self.assertIn("quota_headroom", weights)
        self.assertIn("context_window", weights)

if __name__ == "__main__":
    unittest.main()
