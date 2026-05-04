#!/usr/bin/env bash
set -Eeuo pipefail

cat <<'EOF'
Starting Aegis dev stack through devenv.

Processes:
  orchestrator  cargo-watch
  shim          cargo-watch
  web           Vite dev server
  postgres      devenv service

EOF

exec devenv up
