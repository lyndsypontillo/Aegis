#!/usr/bin/env bash
set -Eeuo pipefail

KERNEL="${1:-${AEGIS_STAGE_KERNEL:-stage/kernels/vmlinux}}"

need() {
  command -v "$1" >/dev/null 2>&1 || {
    echo "Missing required command: $1" >&2
    exit 1
  }
}

need file
need grep
need readelf
need strings

if [ ! -f "${KERNEL}" ]; then
  echo "Stage kernel not found: ${KERNEL}" >&2
  exit 1
fi

if ! file "${KERNEL}" | grep -q 'ELF.*x86-64'; then
  echo "Stage kernel is not an x86-64 ELF vmlinux image: ${KERNEL}" >&2
  file "${KERNEL}" >&2 || true
  exit 1
fi

symbol_pattern='tun_chr_open|tun_chr_ioctl|tun_net_init|tun_set_iff'
string_pattern='Universal TUN/TAP|/dev/net/tun|tun_chr_open|tun_net_init'

symbols="$(readelf -sW "${KERNEL}" 2>/dev/null || true)"
if grep -Eq "${symbol_pattern}" <<<"${symbols}"; then
  echo "Stage kernel OK: built-in TUN/TAP symbols found in ${KERNEL}"
  exit 0
fi

kernel_strings="$(strings "${KERNEL}" 2>/dev/null || true)"
if grep -Eq "${string_pattern}" <<<"${kernel_strings}"; then
  echo "Stage kernel OK: built-in TUN/TAP strings found in ${KERNEL}"
  exit 0
fi

cat >&2 <<EOF
Stage kernel does not appear to include the built-in Linux TUN/TAP driver.

OpenVPN inside the Firecracker Stage needs /dev/net/tun backed by CONFIG_TUN=y.
The current kernel lets the device node exist, but TUN opens fail with:
  open: No such device

Provide a Firecracker-compatible x86_64 vmlinux built with CONFIG_TUN=y, then
install it with one of:

  KERNEL_PATH=/path/to/vmlinux scripts/prepare-firecracker-assets.sh

or:

  cp /path/to/vmlinux stage/kernels/vmlinux
  aegis-start

Current kernel:
  ${KERNEL}
EOF
exit 1
