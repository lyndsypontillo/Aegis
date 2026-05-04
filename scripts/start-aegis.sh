#!/usr/bin/env bash
set -Eeuo pipefail

RUN_DIR="${RUN_DIR:-.appdata/run}"
LOG_DIR="${LOG_DIR:-.appdata/logs}"
NETD_SOCKET="${AEGIS_NETD_SOCKET:-${RUN_DIR}/aegis-netd.sock}"
NETD_PID_FILE="${RUN_DIR}/aegis-netd.pid"
DEVENV_PID_FILE="${RUN_DIR}/devenv-up.pid"

mkdir -p "${RUN_DIR}" "${LOG_DIR}"

if [ ! -x ".venv/bin/python" ]; then
  cat >&2 <<EOF
Warning: .venv/bin/python is missing.
The stack will start, but AI agent turns using the local DeepHat command adapter
will fail until you run:
  scripts/setup-llm-python.sh

EOF
fi

if [ -f "${DEVENV_PID_FILE}" ] && kill -0 "$(cat "${DEVENV_PID_FILE}")" >/dev/null 2>&1; then
  echo "Aegis already appears to be running with devenv PID $(cat "${DEVENV_PID_FILE}")"
  exit 0
fi

echo "Building aegis-netd..."
cargo build -p aegis-netd

echo "Requesting sudo once for the privileged network daemon..."
sudo -v

if [ -S "${NETD_SOCKET}" ]; then
  printf '{"command":"cleanup_all"}\n' | socat - "UNIX-CONNECT:${NETD_SOCKET}" >/dev/null 2>&1 || true
fi

rm -f "${NETD_SOCKET}"
AEGIS_NETD_SOCKET="${NETD_SOCKET}" AEGIS_NETD_TAP_USER="$(id -un)" \
  sudo --preserve-env=AEGIS_NETD_SOCKET,AEGIS_NETD_TAP_USER \
  target/debug/aegis-netd >"${LOG_DIR}/netd.out.log" 2>"${LOG_DIR}/netd.err.log" &
echo "$!" >"${NETD_PID_FILE}"

for _ in $(seq 1 80); do
  if [ -S "${NETD_SOCKET}" ]; then
    break
  fi
  sleep 0.1
done

if [ ! -S "${NETD_SOCKET}" ]; then
  echo "aegis-netd did not create ${NETD_SOCKET}; see ${LOG_DIR}/netd.err.log" >&2
  exit 1
fi

printf '{"command":"health"}\n' | socat - "UNIX-CONNECT:${NETD_SOCKET}" >/dev/null

AEGIS_STAGE_PROVIDER=firecracker AEGIS_NETD_SOCKET="${NETD_SOCKET}" \
  devenv up >"${LOG_DIR}/devenv.out.log" 2>"${LOG_DIR}/devenv.err.log" &
echo "$!" >"${DEVENV_PID_FILE}"

cat <<EOF
Aegis started.

Web UI:
  http://127.0.0.1:5173

Orchestrator:
  http://127.0.0.1:8080/api/health

Logs:
  ${LOG_DIR}/devenv.out.log
  ${LOG_DIR}/devenv.err.log
  ${LOG_DIR}/netd.out.log
  ${LOG_DIR}/netd.err.log

Stop with:
  scripts/stop-aegis.sh
EOF
