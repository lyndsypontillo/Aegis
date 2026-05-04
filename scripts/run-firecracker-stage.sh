#!/usr/bin/env bash
set -Eeuo pipefail

cat >&2 <<'EOF'
scripts/run-firecracker-stage.sh is deprecated.

Firecracker stages are started by the Orchestrator through the Rust
Firecracker API client, with TAP/firewall lifecycle handled by aegis-netd.

Start the full stack with:
  scripts/start-aegis.sh
EOF

exit 1
