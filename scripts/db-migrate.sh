#!/usr/bin/env bash
set -Eeuo pipefail

DATABASE_URL="${DATABASE_URL:-postgres://aegis:aegis@127.0.0.1:5433/aegis}"
MIGRATIONS_DIR="${MIGRATIONS_DIR:-crates/orchestrator/migrations}"

sqlx database create --database-url "${DATABASE_URL}"
sqlx migrate run --database-url "${DATABASE_URL}" --source "${MIGRATIONS_DIR}"
