#!/usr/bin/env bash
# The memory slope of Format 1 relations (scripts/mem/slope.py, test/mem/slope-f1.tsv): what an upgraded 5.x sift_table holds while a whole-table UPDATE, a DELETE and a VACUUM
# run at 1x, 2x and 4x rows with the default sift.backend_cache_kb. A DELETE and a VACUUM are clean; the rows that are
# open say in their REASON the memory of the caches the operation fills, and their ceiling fails a slope that goes back up to what the tombstones held (they follow work_mem).
# Only the testing library creates Format 1 (sift.test_create_format1), so the release library skips.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
REPO=${SIFT_REPO:?}

[[ -r /proc/self/status ]] || { echo '1..0 # SKIP needs /proc'; exit 0; }
node_init f1s 97 "autovacuum = off
max_parallel_workers_per_gather = 0
shared_buffers = 64MB
max_wal_size = 1GB
sift.async_maintenance = off"
node_start f1s || bail "start failed"
if [[ $(sql f1s "SHOW debug_assertions") == on ]]; then echo '1..0 # SKIP an assert build checks every allocation: its resident peaks are not those of a release server'; exit 0; fi
sql f1s "CREATE EXTENSION pg_sift" >/dev/null || bail "extension failed"
if [[ $(sql f1s "SELECT count(*) FROM pg_available_extensions WHERE name = 'pg_sift_test'") == 0 ]]; then echo '1..0 # SKIP the release library creates only Format 2.0'; exit 0; fi
sql f1s "CREATE EXTENSION pg_sift_test" "ALTER SYSTEM SET sift.test_create_format1 = on" "SELECT pg_reload_conf()" >/dev/null || bail "format setting failed"
wait_for "[[ \$(sql f1s 'SHOW sift.test_create_format1') == on ]]" 10 || bail "Format 1 not set"

slope() { PGHOST=$(dir f1s)/sock PGPORT=$(port f1s) PGUSER=postgres PGDATABASE=postgres MEM_SLOPE_TSV="$REPO/test/mem/slope-f1.tsv" python3 -I "$REPO/scripts/mem/slope.py" "$@"; }
measure() { slope run --rows "${MEM_SLOPE_ROWS:-50000}" 2>"$(dir f1s)/slope.err"; }
RUNS=$(knob MEM_SLOPE_RUNS 2 1)
out=$(MEM_SLOPE_RUNS=$RUNS measure) || {
	if ((RUNS == 1)); then diag "$out"; out=$(MEM_SLOPE_RUNS=2 measure); fi
}
lines=$(grep '^SLOPE ' <<<"$out")
scopes=$(grep '^SCOPES ' <<<"$out" || true)
[[ -z $scopes ]] || diag "$scopes"
n=$(grep -c . <<<"$lines")
plan $((n + 1))
check "every case ran" test "$n" -eq "$(slope list | grep -c .)"
while IFS= read -r l; do
	[[ -n $l ]] || continue
	slope_case "$l"
done <<<"$lines"
finish
