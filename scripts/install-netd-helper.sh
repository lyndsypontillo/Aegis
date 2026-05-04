#!/usr/bin/env bash
set -Eeuo pipefail

HELPER="${AEGIS_NETD_HELPER:-.appdata/bin/aegis-netd-cap}"
HELPER_DIR="$(dirname "${HELPER}")"
TMP_HELPER="${HELPER}.tmp"

mkdir -p "${HELPER_DIR}"

echo "Building aegis-netd..."
cargo build -p aegis-netd

cp target/debug/aegis-netd "${TMP_HELPER}"

mv "${TMP_HELPER}" "${HELPER}"
sudo setcap 'cap_net_admin,cap_net_raw,cap_setpcap+eip' "${HELPER}"
chmod 755 "${HELPER}"
if [ ! -x "${HELPER}" ]; then
  echo "Failed to install ${HELPER}" >&2
  exit 1
fi

cat <<EOF
Installed ${HELPER} with file capabilities.

This prompts for sudo once. devenv up can then launch aegis-netd without an
interactive password prompt hidden behind process-compose logs.
EOF

if command -v getcap >/dev/null 2>&1; then
  getcap "${HELPER}" || true
fi
