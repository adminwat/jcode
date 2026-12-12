#!/usr/bin/env bash
# Probe the runtime's authenticated canonical router without tools or credential overrides.
set -euo pipefail
binary=${JCODE_BIN:-jcode}
python3 - "$binary" <<'PY'
import subprocess
import sys

marker = "AUTHENTICATED_ROUTING_SMOKE_OK"
try:
    result = subprocess.run(
        [sys.argv[1], "run", "--tool-profile", "none", "--quiet", "--no-update",
         "--no-selfdev", "Reply with exactly " + marker],
        capture_output=True, text=True, timeout=90,
    )
except (OSError, subprocess.TimeoutExpired) as error:
    sys.exit(str(error))
if result.returncode or result.stderr or result.stdout.strip() != marker:
    sys.stdout.write(result.stdout)
    sys.stderr.write(result.stderr)
    sys.exit(result.returncode or "Authenticated routing smoke rejected warnings or unexpected response")
print(marker + " (stderr=0)")
PY
