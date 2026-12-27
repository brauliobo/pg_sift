#!/usr/bin/env bash
# Compile every test and benchmark where PostgreSQL server headers are installed. The Linux lint job installs them.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
# a run of CI, or a pinned PG_CONFIG, needs the headers: there a missing one fails instead of skipping
pg_config=${PG_CONFIG:-pg_config}
unavailable() { echo "$1 unavailable: test/unit not compiled"; [[ -z ${CI:-}${PG_CONFIG:-} ]] || exit 1; exit 0; }
command -v "$pg_config" >/dev/null || unavailable pg_config
[[ -f "$("$pg_config" --includedir-server)/postgres.h" ]] || unavailable "PostgreSQL server headers"

do_compile() {
	local out
	out=$(mktemp -d)
	trap 'rm -rf "$out"' RETURN
	make -s -C "$ROOT/test/unit" -j"${UNIT_COMPILE_JOBS:-4}" PG_CONFIG="$pg_config" OUT="$out" compile
	echo "every test and benchmark of test/unit compiles"
}

if [[ ${1:-} == --run ]]; then
	do_compile
	exit 0
fi

if [[ -z ${CI:-} && -z ${SIFT_LINT_NOCACHE:-} ]]; then
	pg_ver=$("$pg_config" --version 2>/dev/null || true)
	pg_inc=$("$pg_config" --includedir-server 2>/dev/null || true)
	cc_ver=$("${CC:-gcc}" --version 2>/dev/null | head -n 1 || true)
	digest=$(printf '%s\n' "$pg_config" "$pg_ver" "$pg_inc" "$cc_ver" | "$ROOT/scripts/build/sha256.sh" | cut -c1-64)
	exec "$ROOT/scripts/check/lint-cache.sh" unit-compile --digest "$digest" include postgres shaders test/unit test/common scripts/check/unit-compile.sh -- "$ROOT/scripts/check/unit-compile.sh" --run
fi
do_compile
