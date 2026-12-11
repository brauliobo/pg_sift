#!/usr/bin/env bash
# Compile every test and benchmark where PostgreSQL server headers are installed. The Linux lint job installs them.
set -euo pipefail
pg_config=${PG_CONFIG:-pg_config}
command -v "$pg_config" >/dev/null || { echo "pg_config unavailable: test/unit not compiled"; exit 0; }
includedir=$("$pg_config" --includedir-server)
[[ -f "$includedir/postgres.h" ]] || { echo "PostgreSQL server headers unavailable: test/unit not compiled"; exit 0; }
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
make -s -C "$(dirname "$0")/../../test/unit" -j4 PG_CONFIG="$pg_config" OUT="$out" compile
echo "every test and benchmark of test/unit compiles"
