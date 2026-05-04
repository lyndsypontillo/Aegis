#!/usr/bin/env bash
set -Eeuo pipefail

NAME="${1:-}"

if [ -z "${NAME}" ]; then
  echo "Usage: scripts/db-new-migration.sh <name>" >&2
  exit 1
fi

sqlx migrate add --source crates/orchestrator/migrations "${NAME}"
