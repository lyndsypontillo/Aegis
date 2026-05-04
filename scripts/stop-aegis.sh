#!/usr/bin/env bash
set -Eeuo pipefail

RUN_DIR="${RUN_DIR:-.appdata/run}"
NETD_SOCKET="${AEGIS_NETD_SOCKET:-${RUN_DIR}/aegis-netd.sock}"
HELPER="${AEGIS_NETD_HELPER:-.appdata/bin/aegis-netd-cap}"
NETD_PID_FILE="${RUN_DIR}/aegis-netd.pid"
DEVENV_PID_FILE="${RUN_DIR}/devenv-up.pid"

if [ -f "${DEVENV_PID_FILE}" ]; then
  devenv_pid="$(cat "${DEVENV_PID_FILE}")"
  if kill -0 "${devenv_pid}" >/dev/null 2>&1; then
    kill "${devenv_pid}" >/dev/null 2>&1 || true
  fi
  rm -f "${DEVENV_PID_FILE}"
fi

if [ -S "${NETD_SOCKET}" ]; then
  printf '{"command":"cleanup_all"}\n' | socat - "UNIX-CONNECT:${NETD_SOCKET}" >/dev/null 2>&1 || true
fi

if [ -x "${HELPER}" ]; then
  timeout 5s "${HELPER}" --cleanup-all >/dev/null 2>&1 || true
fi

if [ -f "${NETD_PID_FILE}" ]; then
  netd_pid="$(cat "${NETD_PID_FILE}")"
  if kill -0 "${netd_pid}" >/dev/null 2>&1; then
    kill "${netd_pid}" >/dev/null 2>&1 || true
  fi
  rm -f "${NETD_PID_FILE}"
fi

rm -f "${NETD_SOCKET}"
scripts/stop-llm.sh || true
echo "Aegis stopped."
