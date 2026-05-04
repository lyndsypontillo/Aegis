#!/usr/bin/env bash
set -Eeuo pipefail

TARGET="${TARGET:-x86_64-unknown-linux-musl}"
PROFILE="${PROFILE:-release}"
PACKAGE="${PACKAGE:-aegis-shim}"
BIN="${BIN:-aegis-shim}"

need() {
  command -v "$1" >/dev/null 2>&1 || {
    echo "Missing required command: $1" >&2
    exit 1
  }
}

need cargo
need rustc

if [ "${TARGET}" = "x86_64-unknown-linux-musl" ]; then
  need x86_64-unknown-linux-musl-gcc
  export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="${CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER:-x86_64-unknown-linux-musl-gcc}"
fi

sysroot="$(rustc --print sysroot)"
if [ ! -d "${sysroot}/lib/rustlib/${TARGET}" ]; then
  cat >&2 <<EOF
Rust standard library for ${TARGET} is not installed in:
  ${sysroot}

Inside this project, use the Nix dev shell from devenv.nix. It provides a fenix
toolchain with the musl target:
  devenv shell scripts/build-static-shim.sh
EOF
  exit 1
fi

echo "Building ${PACKAGE} for ${TARGET}..."
cargo build -p "${PACKAGE}" --target "${TARGET}" --profile "${PROFILE}"

binary="target/${TARGET}/${PROFILE}/${BIN}"
if [ ! -x "${binary}" ]; then
  echo "Expected binary was not produced: ${binary}" >&2
  exit 1
fi

if command -v readelf >/dev/null 2>&1; then
  interp="$(readelf -l "${binary}" 2>/dev/null | sed -n 's/.*Requesting program interpreter: \(.*\)]/\1/p' || true)"
  if [ -n "${interp}" ]; then
    echo "Static build check failed; binary has interpreter: ${interp}" >&2
    exit 1
  fi
fi

echo "Static shim ready: ${binary}"
file "${binary}" || true
