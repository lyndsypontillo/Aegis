#!/usr/bin/env bash
set -Eeuo pipefail

LOG_FILE="${1:?log file required}"
shift

mkdir -p "$(dirname "${LOG_FILE}")"
touch "${LOG_FILE}"

exec > >(tee -a "${LOG_FILE}") 2>&1
echo "Logging to ${LOG_FILE}"
exec "$@"
