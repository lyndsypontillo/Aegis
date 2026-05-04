#!/usr/bin/env bash
set -Eeuo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VENV="${ROOT}/.venv"
TORCH_FLAVOR="${AEGIS_LLM_TORCH_FLAVOR:-cuda}"

export LD_LIBRARY_PATH="/run/opengl-driver/lib:${LD_LIBRARY_PATH:-}"

case "${TORCH_FLAVOR}" in
  cuda)
    TORCH_INDEX_URL="${TORCH_INDEX_URL:-https://download.pytorch.org/whl/cu128}"
    ;;
  cpu)
    TORCH_INDEX_URL="${TORCH_INDEX_URL:-https://download.pytorch.org/whl/cpu}"
    ;;
  *)
    echo "Unsupported AEGIS_LLM_TORCH_FLAVOR=${TORCH_FLAVOR}; use cuda or cpu." >&2
    exit 1
    ;;
esac

if [ -d "${VENV}" ]; then
  uv venv --clear "${VENV}"
else
  uv venv "${VENV}"
fi
echo "Installing PyTorch from ${TORCH_INDEX_URL}"
uv pip install --python "${VENV}/bin/python" \
  --index-url "${TORCH_INDEX_URL}" \
  torch
uv pip install --python "${VENV}/bin/python" \
  transformers \
  accelerate \
  safetensors \
  sentencepiece \
  protobuf

"${VENV}/bin/python" - <<'PY'
import torch
import transformers

print(f"torch {torch.__version__}")
print(f"transformers {transformers.__version__}")
print(f"cuda available: {torch.cuda.is_available()}")
if torch.cuda.is_available():
    print(f"cuda device: {torch.cuda.get_device_name(0)}")
PY

cat <<EOF
LLM Python environment ready:
  ${VENV}

aegis-start prepares the stack and lets devenv up run the persistent local DeepHat server:
  aegis-start

The Orchestrator uses:
  AEGIS_LLM_PROVIDER=openai-compatible
  AEGIS_LLM_BASE_URL=http://127.0.0.1:8000/v1

PyTorch install flavor:
  AEGIS_LLM_TORCH_FLAVOR=${TORCH_FLAVOR}
  TORCH_INDEX_URL=${TORCH_INDEX_URL}
EOF
