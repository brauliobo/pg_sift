#!/usr/bin/env bash
# Fast deterministic structural performance regression gate for Format 2 (test/perf_f2/).
# Works both standalone (via scripts/pgtest.sh) and pooled (CLUSTER=1 / PGPORT already running).
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
ARGS=("$@")
DB_NAME=${F2_PERF_DB:-f2_perf_gate_$$}

if [[ -n ${PGPORT:-} ]] && pg_isready -q ${PGHOST:+-h "$PGHOST"} -p "$PGPORT" 2>/dev/null; then
	exec python3 -I "$REPO/test/perf_f2/run.py" --db "$DB_NAME" "${ARGS[@]}"
fi

eval "$("$REPO/scripts/pgtest.sh" env)"
if pg_isready -q -h "$PGHOST" -p "$PGPORT" 2>/dev/null; then
	exec python3 -I "$REPO/test/perf_f2/run.py" --db "$DB_NAME" "${ARGS[@]}"
fi

exec "$REPO/scripts/pgtest.sh" run python3 -I "$REPO/test/perf_f2/run.py" --db "$DB_NAME" "${ARGS[@]}"
