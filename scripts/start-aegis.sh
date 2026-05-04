#!/usr/bin/env bash
set -Eeuo pipefail

cat <<'EOF'
Preparing Aegis dev stack.

This may prompt for sudo to install the netd capability helper and update the
Kali rootfs Shim. After setup, devenv up starts Postgres, netd, Orchestrator,
Shim, and the Web UI.

EOF

scripts/install-netd-helper.sh
scripts/update-rootfs-shim.sh

if [ "${AEGIS_LLM_PROVIDER:-command}" = "command" ]; then
  if [ ! -x ".venv/bin/python" ]; then
    cat >&2 <<'EOF'
Missing LLM Python environment.

Run:
  scripts/setup-llm-python.sh
EOF
    exit 1
  fi

  .venv/bin/python - <<'PY'
import torch
import transformers
PY
fi

exec devenv up
