#!/usr/bin/env bash
# Compile every test and benchmark where PostgreSQL server headers are installed. The Linux lint job installs them.
set -euo pipefail
# a run of CI, or a pinned PG_CONFIG, needs the headers: there a missing one fails instead of skipping
pg_config=${PG_CONFIG:-pg_config}
unavailable() { echo "$1 unavailable: test/unit not compiled"; [[ -z ${CI:-}${PG_CONFIG:-} ]] || exit 1; exit 0; }
command -v "$pg_config" >/dev/null || unavailable pg_config
[[ -f "$("$pg_config" --includedir-server)/postgres.h" ]] || unavailable "PostgreSQL server headers"
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
make -s -C "$(dirname "$0")/../../test/unit" -j4 PG_CONFIG="$pg_config" OUT="$out" compile
echo "every test and benchmark of test/unit compiles"
