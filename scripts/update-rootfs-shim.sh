#!/usr/bin/env bash
set -Eeuo pipefail

ROOTFS="${ROOTFS:-stage/rootfs/kali-aegis.ext4}"
MOUNT_DIR="${MOUNT_DIR:-.stage-work/mnt-rootfs}"
SHIM_PATH="${SHIM_PATH:-target/x86_64-unknown-linux-musl/release/aegis-shim}"
BUILD_SHIM="${BUILD_SHIM:-1}"

need() {
  command -v "$1" >/dev/null 2>&1 || {
    echo "Missing required command: $1" >&2
    exit 1
  }
}

need file
need mount
need umount

if [ "$(id -u)" -eq 0 ]; then
  SUDO=""
else
  need sudo
  SUDO="sudo"
  if ! sudo -n true 2>/dev/null; then
    cat >&2 <<EOF
Updating the rootfs requires mount privileges.

Run this from an interactive shell where sudo can prompt:
  devenv shell scripts/update-rootfs-shim.sh

Or configure a narrow passwordless sudo rule for:
  mount -o loop,rw <rootfs> <mount-dir>
  umount <mount-dir>
  install ... <mount-dir>/usr/local/bin/aegis-shim
EOF
    exit 1
  fi
fi

if [ "${BUILD_SHIM}" = "1" ]; then
  scripts/build-static-shim.sh
fi

if [ ! -f "${ROOTFS}" ]; then
  echo "Rootfs image not found: ${ROOTFS}" >&2
  exit 1
fi

if [ ! -x "${SHIM_PATH}" ]; then
  echo "Shim binary not found or not executable: ${SHIM_PATH}" >&2
  exit 1
fi

if command -v readelf >/dev/null 2>&1; then
  interp="$(readelf -l "${SHIM_PATH}" 2>/dev/null | sed -n 's/.*Requesting program interpreter: \(.*\)]/\1/p' || true)"
  if [ -n "${interp}" ]; then
    echo "Refusing to install non-static Shim. Interpreter: ${interp}" >&2
    exit 1
  fi
fi

mkdir -p "${MOUNT_DIR}"

mounted=0
cleanup() {
  if [ "${mounted}" = "1" ]; then
    ${SUDO} umount "${MOUNT_DIR}"
  fi
}
trap cleanup EXIT

echo "Mounting ${ROOTFS}..."
${SUDO} mount -o loop,rw "${ROOTFS}" "${MOUNT_DIR}"
mounted=1

echo "Installing ${SHIM_PATH} into rootfs..."
${SUDO} install -D -m 0755 "${SHIM_PATH}" "${MOUNT_DIR}/usr/local/bin/aegis-shim"

echo "Installing Firecracker init script..."
${SUDO} install -D -m 0755 scripts/stage-firecracker-init.sh "${MOUNT_DIR}/firecracker-init"

echo "Ensuring stage-side tunnel directories exist..."
${SUDO} install -d -m 0755 "${MOUNT_DIR}/etc/aegis" "${MOUNT_DIR}/run/aegis" "${MOUNT_DIR}/var/log"
${SUDO} install -d -m 0700 "${MOUNT_DIR}/etc/aegis/tunnels"

echo "Refreshing Shim runtime environment..."
tmp_env="$(mktemp)"
cat >"${tmp_env}" <<'EOF'
export AEGIS_ENABLE_SHELL=1
export AEGIS_ENABLE_OPENVPN=1
export AEGIS_SHIM_HOST=0.0.0.0
export AEGIS_SHIM_PORT=19090
export AEGIS_TUNNEL_DIR=/etc/aegis/tunnels
export AEGIS_OPENVPN_PID=/run/aegis/openvpn.pid
export AEGIS_OPENVPN_LOG=/var/log/openvpn-aegis.log
export AEGIS_SHELL_WORKDIR=/root
export RUST_LOG=aegis_shim=info,tower_http=info
EOF
${SUDO} install -m 0644 "${tmp_env}" "${MOUNT_DIR}/etc/aegis/shim.env"
rm -f "${tmp_env}"

sync

echo "Updated Shim in ${ROOTFS}"
file "${SHIM_PATH}" || true
