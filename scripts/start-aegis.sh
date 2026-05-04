#!/usr/bin/env bash
set -Eeuo pipefail

cat <<'EOF'
Preparing Aegis dev stack.

This may prompt for sudo to install the netd capability helper and update the
Kali rootfs Shim. It then hands off to devenv up for Postgres, the LLM, netd,
Orchestrator, Shim, and the Web UI.

EOF

scripts/check-stage-kernel.sh
scripts/install-netd-helper.sh
scripts/update-rootfs-shim.sh

LLM_PROVIDER="${AEGIS_LLM_PROVIDER:-openai-compatible}"

if [ "${LLM_PROVIDER}" = "command" ] || [ "${LLM_PROVIDER}" = "openai-compatible" ]; then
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

if [ "${LLM_PROVIDER}" = "openai-compatible" ]; then
  scripts/stop-llm.sh || true
else
  echo "Skipping persistent LLM server for AEGIS_LLM_PROVIDER=${LLM_PROVIDER}."
fi

exec devenv up
