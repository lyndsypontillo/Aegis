#!/usr/bin/env bash
set -Eeuo pipefail

RUN_DIR="${RUN_DIR:-.appdata/run}"
NETD_SOCKET="${AEGIS_NETD_SOCKET:-${RUN_DIR}/aegis-netd.sock}"
HELPER="${AEGIS_NETD_HELPER:-.appdata/bin/aegis-netd-cap}"

mkdir -p "${RUN_DIR}"

if [ ! -x "${HELPER}" ]; then
  cat >&2 <<EOF
aegis-netd helper is not installed.

Run this once from an interactive shell:
  scripts/install-netd-helper.sh

Then run:
  devenv up
EOF
  exit 1
fi

cargo build -p aegis-netd

if ! cmp -s target/debug/aegis-netd "${HELPER}"; then
  cat >&2 <<EOF
aegis-netd helper is stale.

The checked-in source built a different binary than ${HELPER}. Reinstall the
capability helper from an interactive shell so devenv up does not run an old
privileged netd:
  scripts/install-netd-helper.sh

Then run:
  devenv up
EOF
  exit 1
fi

if [ -S "${NETD_SOCKET}" ]; then
  printf '{"command":"cleanup_all"}\n' | socat - "UNIX-CONNECT:${NETD_SOCKET}" >/dev/null 2>&1 || true
fi

rm -f "${NETD_SOCKET}"

export AEGIS_NETD_SOCKET="${NETD_SOCKET}"
export AEGIS_NETD_TAP_USER="${AEGIS_NETD_TAP_USER:-$(id -un)}"

exec "${HELPER}"
