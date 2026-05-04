#!/usr/bin/env bash
set -Eeuo pipefail

DATABASE_URL="${DATABASE_URL:-postgres://aegis:aegis@127.0.0.1:5433/aegis}"
MIGRATIONS_DIR="${MIGRATIONS_DIR:-crates/orchestrator/migrations}"

sqlx migrate info --database-url "${DATABASE_URL}" --source "${MIGRATIONS_DIR}"
