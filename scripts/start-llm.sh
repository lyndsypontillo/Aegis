#!/usr/bin/env bash
set -Eeuo pipefail

RUN_DIR="${RUN_DIR:-.appdata/run}"
LOG_DIR="${LOG_DIR:-.appdata/logs}"
PID_FILE="${AEGIS_LLM_PID_FILE:-${RUN_DIR}/aegis-llm.pid}"
LOG_FILE="${AEGIS_LLM_LOG_FILE:-${LOG_DIR}/llm.log}"
HOST="${AEGIS_LLM_HOST:-127.0.0.1}"
PORT="${AEGIS_LLM_PORT:-8000}"
TIMEOUT_SECONDS="${AEGIS_LLM_STARTUP_TIMEOUT:-900}"
STABLE_SECONDS="${AEGIS_LLM_HEALTH_STABLE_SECONDS:-3}"
HEALTH_URL="http://${HOST}:${PORT}/health"

mkdir -p "${RUN_DIR}" "${LOG_DIR}"

if curl -fsS "${HEALTH_URL}" >/dev/null 2>&1; then
  echo "LLM server is already healthy at ${HEALTH_URL}"
  exit 0
fi

if [ -f "${PID_FILE}" ]; then
  old_pid="$(cat "${PID_FILE}")"
  if kill -0 "${old_pid}" >/dev/null 2>&1; then
    echo "LLM process ${old_pid} is running but not healthy yet; waiting."
  else
    rm -f "${PID_FILE}"
  fi
fi

if [ ! -f "${PID_FILE}" ]; then
  echo "Starting standalone LLM server. Logs: ${LOG_FILE}"
  {
    echo
    echo "==== $(date -Is) starting aegis LLM server ===="
  } >>"${LOG_FILE}"

  if command -v setsid >/dev/null 2>&1; then
    nohup setsid scripts/run-llm-server.sh >>"${LOG_FILE}" 2>&1 &
  else
    nohup scripts/run-llm-server.sh >>"${LOG_FILE}" 2>&1 &
  fi
  echo "$!" >"${PID_FILE}"
fi

pid="$(cat "${PID_FILE}")"
deadline=$((SECONDS + TIMEOUT_SECONDS))
while [ "${SECONDS}" -lt "${deadline}" ]; do
  if curl -fsS "${HEALTH_URL}" >/dev/null 2>&1; then
    sleep "${STABLE_SECONDS}"
    if kill -0 "${pid}" >/dev/null 2>&1 && curl -fsS "${HEALTH_URL}" >/dev/null 2>&1; then
      echo "LLM server is healthy at ${HEALTH_URL}"
      exit 0
    fi
  fi

  if ! kill -0 "${pid}" >/dev/null 2>&1; then
    echo "LLM process ${pid} exited before becoming healthy." >&2
    echo "Recent LLM logs:" >&2
    tail -80 "${LOG_FILE}" >&2 || true
    rm -f "${PID_FILE}"
    exit 1
  fi

  sleep 5
done

echo "Timed out waiting for LLM server at ${HEALTH_URL}." >&2
echo "Recent LLM logs:" >&2
tail -80 "${LOG_FILE}" >&2 || true
exit 1
