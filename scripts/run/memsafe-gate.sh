#!/usr/bin/env bash
# The memory-safety gate of a change, before a push (make memsafe-gate): the structural checks of the PostgreSQL idioms (scripts/check/pg-struct.py, scripts/check/pg-catch.sh),
# the static analysis of the files the change touches (scripts/check/analyze.sh --diff), then the unit tests of the allocation and decoding paths plain and under ASan+UBSan.
#   scripts/run/memsafe-gate.sh [BASE]   BASE as for analyze.sh --diff (default ANALYZE_BASE, else origin/main); the unit tests build in $SIFT_TMP/memsafe-unit (/tmp without SIFT_TMP)
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail
cd "$(dirname "$0")/../.."

UNITS='check-agg/vexpr/compile check-bm25/segcache_oom check-col/f2/cube/ceilings'

python3 -I scripts/check/pg-struct.py --selftest
python3 -I scripts/check/pg-struct.py
scripts/check/pg-catch.sh --selftest
scripts/check/pg-catch.sh
scripts/check/analyze.sh --diff ${1:+"$1"}
for mode in plain asan; do
	nice make -s -C test/unit -j"${SIFT_MAKE_JOBS:-4}" OUT="${SIFT_TMP:-/tmp}/memsafe-unit" MODE=$mode $UNITS
done
echo "memsafe-gate: passed"
