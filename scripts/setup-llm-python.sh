#!/usr/bin/env bash
set -Eeuo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VENV="${ROOT}/.venv"

uv venv "${VENV}"
uv pip install --python "${VENV}/bin/python" \
  --index-url https://download.pytorch.org/whl/cpu \
  torch
uv pip install --python "${VENV}/bin/python" \
  transformers \
  accelerate \
  safetensors \
  sentencepiece \
  protobuf

cat <<EOF
LLM Python environment ready:
  ${VENV}

The Orchestrator uses:
  AEGIS_LLM_PROVIDER=command
  AEGIS_LLM_COMMAND=scripts/deephat-agent-command.sh
EOF
