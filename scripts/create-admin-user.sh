#!/usr/bin/env bash
set -Eeuo pipefail

EMAIL="${1:-}"
PASSWORD="${2:-}"

if [ -z "${EMAIL}" ]; then
  read -r -p "Admin email: " EMAIL
fi

if [ -z "${PASSWORD}" ]; then
  read -r -s -p "Admin password: " PASSWORD
  echo
fi

scripts/db-migrate.sh
cargo run -p aegis-orchestrator --bin aegis-user -- "${EMAIL}" admin "${PASSWORD}"
