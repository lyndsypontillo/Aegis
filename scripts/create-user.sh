#!/usr/bin/env bash
set -Eeuo pipefail

EMAIL="${1:-}"
PASSWORD="${2:-}"

if [ -z "${EMAIL}" ]; then
  read -r -p "User email: " EMAIL
fi

if [ -z "${PASSWORD}" ]; then
  read -r -s -p "User password: " PASSWORD
  echo
fi

scripts/db-migrate.sh
cargo run -p aegis-orchestrator --bin aegis-user -- "${EMAIL}" customer "${PASSWORD}"
