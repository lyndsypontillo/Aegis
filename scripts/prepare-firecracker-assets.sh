#!/usr/bin/env bash
set -Eeuo pipefail

ROOTFS_SIZE="${ROOTFS_SIZE:-16G}"
PROFILE="${PROFILE:-release}"
STAGE_DIR="${STAGE_DIR:-stage}"
WORK_DIR="${WORK_DIR:-.stage-work}"
ROOTDIR="${WORK_DIR}/kali-root"
STATIC_TARGET="${STATIC_TARGET:-x86_64-unknown-linux-musl}"

need() {
  command -v "$1" >/dev/null 2>&1 || {
    echo "Missing required command: $1" >&2
    exit 1
  }
}

shell_quote() {
  local s="${1:-}"
  printf "'%s'" "${s//\'/\'\\\'\'}"
}

need curl
need docker
need sudo
need tar
need grep
need sort
need tail
need mkfs.ext4
need e2fsck
need file

mkdir -p "${STAGE_DIR}/kernels" "${STAGE_DIR}/rootfs" "${WORK_DIR}"

if [ -n "${SHIM_PATH:-}" ]; then
  shim_source="${SHIM_PATH}"
else
  scripts/build-static-shim.sh
  shim_source="./target/${STATIC_TARGET}/${PROFILE}/aegis-shim"
fi

if [ ! -x "${shim_source}" ]; then
  echo "Shim exists but is not executable: ${shim_source}" >&2
  exit 1
fi

echo "Using shim: ${shim_source}"

if command -v readelf >/dev/null 2>&1; then
  interp="$(readelf -l "${shim_source}" 2>/dev/null | sed -n 's/.*Requesting program interpreter: \(.*\)]/\1/p' || true)"

  if [ -n "${interp}" ]; then
    cat >&2 <<EOF

Refusing to embed a dynamically linked aegis-shim:
  ${interp}

Build a static Shim first:
  scripts/build-static-shim.sh
  SHIM_PATH=./target/x86_64-unknown-linux-musl/release/aegis-shim $0

EOF
    exit 1
  fi
fi

echo "[1/4] Preparing Firecracker-compatible kernel..."

if [ -n "${KERNEL_PATH:-}" ]; then
  echo "Copying kernel from KERNEL_PATH=${KERNEL_PATH}"
  cp "${KERNEL_PATH}" "${STAGE_DIR}/kernels/vmlinux"
elif [ -n "${KERNEL_URL:-}" ]; then
  echo "Downloading kernel from KERNEL_URL=${KERNEL_URL}"
  curl -fL "${KERNEL_URL}" -o "${STAGE_DIR}/kernels/vmlinux"
else
  ARCH="$(uname -m)"
  release_url="https://github.com/firecracker-microvm/firecracker/releases"
  latest_version="$(basename "$(curl -fsSLI -o /dev/null -w '%{url_effective}' "${release_url}/latest")")"
  CI_VERSION="${latest_version%.*}"

  kernel_key="$({
    curl -fsSL "http://spec.ccfc.min.s3.amazonaws.com/?prefix=firecracker-ci/${CI_VERSION}/${ARCH}/vmlinux-&list-type=2" \
      | grep -oP "(?<=<Key>)(firecracker-ci/${CI_VERSION}/${ARCH}/vmlinux-[0-9]+\.[0-9]+\.[0-9]{1,3})(?=</Key>)" \
      | sort -V \
      | tail -n1
  } || true)"

  if [ -z "${kernel_key}" ]; then
    cat >&2 <<EOF
Could not auto-discover a Firecracker CI kernel for:
  arch: ${ARCH}
  Firecracker CI version: ${CI_VERSION}

Pass one explicitly instead:
  KERNEL_PATH=/path/to/vmlinux $0
or:
  KERNEL_URL=https://.../vmlinux $0
EOF
    exit 1
  fi

  echo "Downloading ${kernel_key}"
  curl -fL "https://s3.amazonaws.com/spec.ccfc.min/${kernel_key}" \
    -o "${STAGE_DIR}/kernels/vmlinux"
fi

chmod 0644 "${STAGE_DIR}/kernels/vmlinux"
file "${STAGE_DIR}/kernels/vmlinux"
scripts/check-stage-kernel.sh "${STAGE_DIR}/kernels/vmlinux"

echo "[2/4] Building Kali rootfs contents with Docker..."

container="kali-aegis-rootfs-build"
docker rm -f "${container}" >/dev/null 2>&1 || true

docker run --name "${container}" docker.io/kalilinux/kali-rolling bash -lc '
set -eux

export DEBIAN_FRONTEND=noninteractive

apt-get update

apt-get install -y \
  kali-linux-headless \
  openssh-server \
  openvpn \
  iproute2 \
  iputils-ping \
  isc-dhcp-client \
  ca-certificates \
  bash \
  sudo \
  procps \
  util-linux \
  net-tools \
  curl

echo "root:root" | chpasswd

mkdir -p /run/sshd /etc/openvpn/client /etc/aegis /var/log

sed -i "s/^#\?PermitRootLogin .*/PermitRootLogin yes/" /etc/ssh/sshd_config || true
sed -i "s/^#\?PasswordAuthentication .*/PasswordAuthentication yes/" /etc/ssh/sshd_config || true

apt-get clean
rm -rf /var/lib/apt/lists/* /tmp/* /var/tmp/*
'

sudo rm -rf "${ROOTDIR}"
mkdir -p "${ROOTDIR}"

docker export "${container}" | sudo tar --numeric-owner -xpf - -C "${ROOTDIR}"
docker rm "${container}" >/dev/null

echo "[3/4] Installing static aegis-shim and init script..."

sudo install -D -m 0755 "${shim_source}" "${ROOTDIR}/usr/local/bin/aegis-shim"

sudo mkdir -p "${ROOTDIR}/etc/aegis"
sudo install -d -m 0700 "${ROOTDIR}/etc/aegis/tunnels"
sudo install -d -m 0755 "${ROOTDIR}/run/aegis"
quoted_args="$(shell_quote "${AEGIS_SHIM_ARGS:-}")"
sudo tee "${ROOTDIR}/etc/aegis/shim.env" >/dev/null <<EOF
export AEGIS_SHIM_ARGS=${quoted_args}
export AEGIS_SHIM_HOST=0.0.0.0
export AEGIS_SHIM_PORT=19090
export AEGIS_ENABLE_SHELL=1
export AEGIS_ENABLE_OPENVPN=1
export AEGIS_TUNNEL_DIR=/etc/aegis/tunnels
export AEGIS_OPENVPN_PID=/run/aegis/openvpn.pid
export AEGIS_OPENVPN_LOG=/var/log/openvpn-aegis.log
EOF
sudo chmod 0644 "${ROOTDIR}/etc/aegis/shim.env"

sudo install -D -m 0755 scripts/stage-firecracker-init.sh "${ROOTDIR}/firecracker-init"

sudo tee "${ROOTDIR}/etc/fstab" >/dev/null <<'EOF'
/dev/vda / ext4 defaults 0 1
proc /proc proc defaults 0 0
sysfs /sys sysfs defaults 0 0
devtmpfs /dev devtmpfs mode=0755 0 0
EOF

echo "[4/4] Creating ext4 rootfs image..."

rm -f "${STAGE_DIR}/rootfs/kali-aegis.ext4"
truncate -s "${ROOTFS_SIZE}" "${STAGE_DIR}/rootfs/kali-aegis.ext4"
sudo mkfs.ext4 -F -L kali-aegis -d "${ROOTDIR}" "${STAGE_DIR}/rootfs/kali-aegis.ext4"

sudo chown "$(id -u):$(id -g)" \
  "${STAGE_DIR}/rootfs/kali-aegis.ext4" \
  "${STAGE_DIR}/kernels/vmlinux"

cat <<EOF

Done.

Artifacts created:
  ${STAGE_DIR}/kernels/vmlinux
  ${STAGE_DIR}/rootfs/kali-aegis.ext4

Recommended Firecracker boot args:
  console=ttyS0 reboot=k panic=1 pci=off root=/dev/vda rw init=/firecracker-init

EOF

file "${STAGE_DIR}/kernels/vmlinux"
e2fsck -fn "${STAGE_DIR}/rootfs/kali-aegis.ext4" >/dev/null && \
  echo "Rootfs OK: ${STAGE_DIR}/rootfs/kali-aegis.ext4"
