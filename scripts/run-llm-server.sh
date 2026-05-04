#!/usr/bin/env bash
set -Eeuo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PYTHON="${ROOT}/.venv/bin/python"
MODEL_PATH="${AEGIS_MODEL_PATH:-models/DeepHat-V1-7B}"
HOST="${AEGIS_LLM_HOST:-127.0.0.1}"
PORT="${AEGIS_LLM_PORT:-8000}"
DEVICE="${AEGIS_LLM_DEVICE:-auto}"
DTYPE="${AEGIS_LLM_DTYPE:-auto}"

export LD_LIBRARY_PATH="/run/opengl-driver/lib:${LD_LIBRARY_PATH:-}"
export PYTORCH_CUDA_ALLOC_CONF="${PYTORCH_CUDA_ALLOC_CONF:-expandable_segments:True}"

if [ ! -x "${PYTHON}" ]; then
  cat >&2 <<EOF
Missing LLM Python environment: ${PYTHON}

Run:
  scripts/setup-llm-python.sh
EOF
  exit 1
fi

if [ ! -d "${ROOT}/${MODEL_PATH}" ] && [ ! -d "${MODEL_PATH}" ]; then
  echo "Model path not found: ${MODEL_PATH}" >&2
  exit 1
fi

"${PYTHON}" - <<'PY'
import torch
import transformers
print(f"torch {torch.__version__}")
print(f"transformers {transformers.__version__}")
print(f"cuda_available={torch.cuda.is_available()}")
if torch.cuda.is_available():
    print(f"cuda_device={torch.cuda.get_device_name(0)}")
PY

exec "${PYTHON}" "${ROOT}/scripts/deephat-openai-server.py" \
  --model-path "${MODEL_PATH}" \
  --host "${HOST}" \
  --port "${PORT}" \
  --device "${DEVICE}" \
  --dtype "${DTYPE}"
