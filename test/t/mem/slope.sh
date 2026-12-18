#!/usr/bin/env bash
# The memory slope gate (scripts/mem/slope.py, test/mem/slope.tsv): reads, maintenance and writes at 16,384, 32,768 and 65,536 rows with work_mem at 256 kB and
# maintenance_work_mem at 1 MB, every measurement in a fresh backend. An operation holds the memory its setting gives, not memory that follows the table: a clean case
# stays within the noise of a row (12 bytes), an open one (a defect recorded with the slope it was measured at) may not grow faster than its ceiling, and a statement
# repeated in one backend does not make its contexts grow. A row is judged on its basis: the bytes the memory scopes of sift counted (exact, the rows that grow in them) or the resident
# peak (sampled, the rows whose memory is not in a scope; mem_slope_exact.sh proves the exact verdict). One SLOPE line a case (an exact case that fails adds a SCOPES line for each memory scope: its peak at every size and its B/row, so that an outlier is attributed to the scope that moved); a fix of an open case turns its row to clean in the same commit.
# A server built with assertions is skipped: it checks every allocation, so its resident peaks are not those of a release server.
# MEM_SLOPE_SHARD=I/N runs the cases of one shard (crc32 of the case name), MEM_SLOPE_ROWS the smallest size: the slopes do not depend on which cases run beside them.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
REPO=${SIFT_REPO:?}

[[ -r /proc/self/status ]] || { echo '1..0 # SKIP needs /proc'; exit 0; }
node_init ms 33 "autovacuum = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0
shared_buffers = 64MB
max_wal_size = 1GB
sift.async_maintenance = off"
node_start ms || bail "start failed"
if [[ $(sql ms "SHOW debug_assertions") == on ]]; then echo '1..0 # SKIP an assert build checks every allocation: its resident peaks sit 0.7 to 3.2 MB above a normal build on the same exact context bytes'; exit 0; fi
sql ms "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "extension failed"

slope() { PGHOST=$(dir ms)/sock PGPORT=$(port ms) PGUSER=postgres PGDATABASE=postgres python3 -I "$REPO/scripts/mem/slope.py" "$@"; }
list_rc=0
expected=$(slope list 2>"$(dir ms)/list.err") || list_rc=$?
run_rc=0
out=$(slope run --compact ${MEM_SLOPE_ROWS:+--rows "$MEM_SLOPE_ROWS"} 2>"$(dir ms)/slope.err") || run_rc=$?
lines=$(grep '^SLOPE ' <<<"$out" || true)
scopes=$(grep '^SCOPES ' <<<"$out" || true)
retries=$(grep '^RETRY ' <<<"$out" || true)
[[ -z $retries ]] || diag "$retries"
[[ -z $scopes ]] || diag "$scopes"
[[ ! -s "$(dir ms)/list.err" ]] || diag "$(cat "$(dir ms)/list.err")"
[[ ! -s "$(dir ms)/slope.err" ]] || diag "$(cat "$(dir ms)/slope.err")"
actual=$(awk '{print $2}' <<<"$lines")
n=$(grep -c . <<<"$lines" || true)
failed=$(awk 'NF && $NF != "PASS" { c++ } END { print c + 0 }' <<<"$lines")
expected_rc=$((failed > 0 ? 1 : 0))
scopes_ok() { awk '$1 == "SLOPE" && $NF != "PASS" { bad[$2] = 1 } $1 == "SCOPES" { if (!($2 in bad)) exit 1 }' <<<"$out"; }
plan $((n + 3))
check "every case of the shard ran" test "$list_rc" -eq 0 -a -n "$expected" -a "$actual" = "$expected"
check "slope runner exit status ($run_rc) matches $failed failing case(s)" test "$run_rc" -eq "$expected_rc"
check "SCOPES lines match failing SLOPE cases" scopes_ok
while IFS= read -r l; do
	[[ -n $l ]] || continue
	slope_case "$l"
done <<<"$lines"
finish
