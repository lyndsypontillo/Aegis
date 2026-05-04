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

sudo tee "${ROOTDIR}/firecracker-init" >/dev/null <<'EOF'
#!/bin/sh
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

mkdir -p /proc /sys /run /tmp /dev /dev/pts /dev/net /var/log

mount -t devtmpfs devtmpfs /dev 2>/dev/null || true
mkdir -p /dev/pts /dev/net
mount -t proc proc /proc 2>/dev/null || true
mount -t sysfs sysfs /sys 2>/dev/null || true
mount -t devpts devpts /dev/pts 2>/dev/null || true
mount -t tmpfs tmpfs /run 2>/dev/null || true

# OpenVPN needs /dev/net/tun. This only works if the guest kernel has TUN support.
if [ ! -c /dev/net/tun ]; then
  mknod /dev/net/tun c 10 200 2>/dev/null || true
  chmod 0666 /dev/net/tun 2>/dev/null || true
fi

mount -o remount,rw / 2>/dev/null || true

hostname kali-aegis 2>/dev/null || true

mkdir -p /run/sshd
/usr/sbin/sshd 2>/var/log/sshd-start.log || true

# Only works if your Firecracker config attaches a network device.
dhclient eth0 >/var/log/dhclient.log 2>&1 || true

echo "OpenVPN is managed by aegis-shim; not autostarting a baked profile." > /var/log/openvpn-aegis.log

if [ -x /usr/local/bin/aegis-shim ]; then
  echo "Starting aegis-shim..."

  if [ -f /etc/aegis/shim.env ]; then
    . /etc/aegis/shim.env
  fi

  nohup /usr/local/bin/aegis-shim ${AEGIS_SHIM_ARGS:-} \
    >/var/log/aegis-shim.log \
    2>&1 &
else
  echo "Missing /usr/local/bin/aegis-shim" > /var/log/aegis-shim.log
fi

echo
echo "Kali Aegis Firecracker shell on ttyS0"
echo "Serial console has a root shell."
echo
echo "Useful checks:"
echo "  cat /var/log/aegis-shim.log"
echo "  cat /var/log/openvpn-aegis.log"
echo "  ps aux | grep -E 'aegis-shim|openvpn'"
echo

exec setsid sh -c 'exec /bin/bash -l < /dev/ttyS0 > /dev/ttyS0 2>&1'
EOF

sudo chmod 0755 "${ROOTDIR}/firecracker-init"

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
