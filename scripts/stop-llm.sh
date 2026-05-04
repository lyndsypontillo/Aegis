#!/usr/bin/env bash
set -Eeuo pipefail

RUN_DIR="${RUN_DIR:-.appdata/run}"
PID_FILE="${AEGIS_LLM_PID_FILE:-${RUN_DIR}/aegis-llm.pid}"

if [ ! -f "${PID_FILE}" ]; then
  exit 0
fi

pid="$(cat "${PID_FILE}")"
if kill -0 "${pid}" >/dev/null 2>&1; then
  kill "${pid}" >/dev/null 2>&1 || true
  for _ in $(seq 1 20); do
    if ! kill -0 "${pid}" >/dev/null 2>&1; then
      break
    fi
    sleep 0.25
  done
  if kill -0 "${pid}" >/dev/null 2>&1; then
    kill -KILL "${pid}" >/dev/null 2>&1 || true
  fi
fi

rm -f "${PID_FILE}"
