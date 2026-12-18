#!/usr/bin/env bash
# The bounded-memory gate of the external sorts, the parallel aggregate and the scans that spill (scripts/run/par-sorts-gate.py, test/scaling/par_sorts.tsv): every case at 1x, 2x and 4x rows in a fresh
# backend with a small work_mem. A case passes when its peak memory stays within 1.15 of the one at 1x, its growth is at most 2 bytes a row of the memory the scopes of sift count and 8 bytes a row
# of the resident peak, its peak above the start of the backend is at most 2.5 times the hash memory and 4 MB, the temporary files it holds at once are at most 2.5 times what it spills and
# a few files, and none is left (or leaks a resource) after it.
# A server built with assertions is skipped: it checks every allocation, so its resident peaks are not those of a release server.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
REPO=${SIFT_REPO:?}

[[ -r /proc/self/status ]] || { echo '1..0 # SKIP needs /proc'; exit 0; }
node_init ps 34 "autovacuum = off
max_parallel_workers_per_gather = 0
shared_buffers = 64MB
max_wal_size = 1GB
sift.async_maintenance = off"
node_start ps || bail "start failed"
if [[ $(sql ps "SHOW debug_assertions") == on ]]; then echo '1..0 # SKIP an assert build checks every allocation: its resident peaks are not those of a release server'; exit 0; fi
sql ps "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "extension failed"

gate() { PGHOST=$(dir ps)/sock PGPORT=$(port ps) PGUSER=postgres PGDATABASE=postgres python3 -I "$REPO/scripts/run/par-sorts-gate.py" "$@"; }
out=$(gate run --row-scale "$(knob PAR_SORTS_ROW_SCALE 1 3)" --only "${PAR_SORTS_ONLY:-.}" 2>"$(dir ps)/gate.err")
run_rc=$?
expected=$(gate list --only "${PAR_SORTS_ONLY:-.}" 2>"$(dir ps)/list.err")
list_rc=$?
[[ ! -s $(dir ps)/gate.err ]] || diag "$(cat "$(dir ps)/gate.err")"
[[ ! -s $(dir ps)/list.err ]] || diag "$(cat "$(dir ps)/list.err")"
lines=$(grep '^CASE ' <<<"$out" || true)
expected_ids=$(grep . <<<"$expected" || true)
actual_ids=$(sed -n 's/^CASE \([^|]*[^| ]\) *|.*/\1/p' <<<"$lines")
expected_sorted=$(LC_ALL=C sort <<<"$expected_ids")
expected_uniq=$(LC_ALL=C sort -u <<<"$expected_ids")
actual_sorted=$(LC_ALL=C sort <<<"$actual_ids")
actual_uniq=$(LC_ALL=C sort -u <<<"$actual_ids")
done_testing
if (( list_rc != 0 )); then
	not_ok "gate list failed (exit $list_rc)"
elif [[ -z $expected_ids ]]; then
	not_ok "gate list returned no cases"
elif [[ $expected_sorted != "$expected_uniq" ]]; then
	not_ok "gate list returned duplicate case IDs"
elif [[ $actual_sorted != "$actual_uniq" ]]; then
	not_ok "gate run returned duplicate case IDs"
elif [[ $actual_sorted != "$expected_sorted" ]]; then
	not_ok "every expected case ran"
	diag "expected IDs: $(tr '\n' ' ' <<<"$expected_sorted")"
	diag "actual IDs:   $(tr '\n' ' ' <<<"$actual_sorted")"
else
	ok "every expected case ran"
fi
if (( run_rc == 0 )); then
	ok "gate run exited 0"
else
	not_ok "gate run exited $run_rc"
fi
while IFS= read -r l; do
	[[ -n $l ]] || continue
	diag "$l"
	if [[ $l == *" PASS" ]]; then ok "${l#CASE }"; else not_ok "${l#CASE }"; fi
done <<<"$lines"
finish
