#!/usr/bin/env bash
set -Eeuo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PYTHON="${ROOT}/.venv/bin/python"

if [ ! -x "${PYTHON}" ]; then
  cat >&2 <<EOF
Missing LLM Python environment: ${PYTHON}

Run:
  scripts/setup-llm-python.sh
EOF
  exit 1
fi

exec "${PYTHON}" "${ROOT}/scripts/deephat-agent-command.py"
