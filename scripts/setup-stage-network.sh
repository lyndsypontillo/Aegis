#!/usr/bin/env bash
set -Eeuo pipefail

STAGE_SLOT="${STAGE_SLOT:-1}"

network_offset=$((STAGE_SLOT * 4))
third_octet=$((network_offset / 256))
fourth_octet=$((network_offset % 256))

TAP="${TAP:-ag${STAGE_SLOT}}"
HOST_IP="${HOST_IP:-172.30.${third_octet}.$((fourth_octet + 1))}"
GUEST_IP="${GUEST_IP:-172.30.${third_octet}.$((fourth_octet + 2))}"
HOST_CIDR="${HOST_CIDR:-${HOST_IP}/30}"

need() {
  command -v "$1" >/dev/null 2>&1 || {
    echo "Missing required command: $1" >&2
    exit 1
  }
}

need ip
need sudo

if ! sudo -n true 2>/dev/null; then
  cat >&2 <<EOF
Creating a Firecracker TAP device requires sudo.

Run from an interactive shell where sudo can prompt, or configure a narrow
passwordless sudo rule for:
  ip tuntap add/dev delete
  ip addr add/flush
  ip link set
EOF
  exit 1
fi

if ip link show "${TAP}" >/dev/null 2>&1; then
  echo "TAP already exists: ${TAP}"
else
  sudo ip tuntap add dev "${TAP}" mode tap user "$(id -un)"
fi

sudo ip addr flush dev "${TAP}"
sudo ip addr add "${HOST_CIDR}" dev "${TAP}"
sudo ip link set "${TAP}" up

cat <<EOF
Stage TAP ready:
  slot: ${STAGE_SLOT}
  tap: ${TAP}
  host: ${HOST_CIDR}

Default guest control-plane IP used by the Orchestrator Firecracker client for this slot:
  ${GUEST_IP}
EOF
