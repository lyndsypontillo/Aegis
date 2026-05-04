#!/usr/bin/env bash
set -Eeuo pipefail

cat <<'EOF'
Starting Aegis dev stack.

EOF

exec scripts/start-aegis.sh
