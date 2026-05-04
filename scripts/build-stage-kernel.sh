#!/usr/bin/env bash
set -Eeuo pipefail

KERNEL_VERSION="${KERNEL_VERSION:-7.0.3}"
KERNEL_MAJOR="${KERNEL_VERSION%%.*}"
KERNEL_URL="${KERNEL_URL:-https://cdn.kernel.org/pub/linux/kernel/v${KERNEL_MAJOR}.x/linux-${KERNEL_VERSION}.tar.xz}"
WORK_DIR="${WORK_DIR:-.stage-work/kernel-build}"
SRC_ARCHIVE="${WORK_DIR}/linux-${KERNEL_VERSION}.tar.xz"
SRC_DIR="${WORK_DIR}/linux-${KERNEL_VERSION}"
BUILD_DIR="${WORK_DIR}/build-${KERNEL_VERSION}"
OUT="${OUT:-stage/kernels/vmlinux}"

need() {
  command -v "$1" >/dev/null 2>&1 || {
    echo "Missing required command: $1" >&2
    exit 1
  }
}

need bc
need bison
need curl
need flex
need gcc
need make
need tar
need xz

mkdir -p "${WORK_DIR}" "$(dirname "${OUT}")"

if [ ! -f "${SRC_ARCHIVE}" ]; then
  echo "Downloading ${KERNEL_URL}"
  curl -fL "${KERNEL_URL}" -o "${SRC_ARCHIVE}"
fi

if [ ! -d "${SRC_DIR}" ]; then
  echo "Extracting ${SRC_ARCHIVE}"
  tar -C "${WORK_DIR}" -xf "${SRC_ARCHIVE}"
fi

mkdir -p "${BUILD_DIR}"

echo "Configuring Linux ${KERNEL_VERSION} for Firecracker Stage..."
make -C "${SRC_DIR}" O="$(realpath "${BUILD_DIR}")" x86_64_defconfig

config=("${SRC_DIR}/scripts/config" --file "$(realpath "${BUILD_DIR}")/.config")

"${config[@]}" \
  --enable CONFIG_TUN \
  --enable CONFIG_VIRTIO \
  --enable CONFIG_VIRTIO_BLK \
  --enable CONFIG_VIRTIO_NET \
  --enable CONFIG_VIRTIO_MMIO \
  --enable CONFIG_VIRTIO_MMIO_CMDLINE_DEVICES \
  --enable CONFIG_DEVTMPFS \
  --enable CONFIG_DEVTMPFS_MOUNT \
  --enable CONFIG_EXT4_FS \
  --enable CONFIG_INET \
  --enable CONFIG_IP_PNP \
  --enable CONFIG_IP_PNP_DHCP \
  --enable CONFIG_NET \
  --enable CONFIG_NETDEVICES \
  --enable CONFIG_PACKET \
  --enable CONFIG_PROC_FS \
  --enable CONFIG_SERIAL_8250 \
  --enable CONFIG_SERIAL_8250_CONSOLE \
  --enable CONFIG_SYSFS \
  --enable CONFIG_TMPFS \
  --enable CONFIG_UNIX

make -C "${SRC_DIR}" O="$(realpath "${BUILD_DIR}")" olddefconfig

jobs="${JOBS:-$(nproc 2>/dev/null || echo 4)}"
echo "Building vmlinux with ${jobs} jobs..."
make -C "${SRC_DIR}" O="$(realpath "${BUILD_DIR}")" -j"${jobs}" vmlinux

install -m 0644 "${BUILD_DIR}/vmlinux" "${OUT}"
scripts/check-stage-kernel.sh "${OUT}"

echo "Stage kernel ready: ${OUT}"
