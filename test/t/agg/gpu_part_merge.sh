#!/usr/bin/env bash
# Maintenance merges the parts a query has read on the Vulkan device before its scan of the other rows begins: each row is counted once, on an index and on a table. The query waits at
# a gate between the two while another session merges. A query that fails at the gate gives up its parts. A top-N, whose scan begins first, reads the parts of the device too. gpu_test.required=on (PGOPTIONS) makes a server without a usable device a failure; elsewhere the script is skipped.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs the testing library'; exit 0; }
required=; [[ ${PGOPTIONS:-} != *gpu_test.required=on* ]] || required=1
node_init gpu 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
sift.gpu_min_rows = 1
seq_page_cost = 1000
random_page_cost = 1000
max_parallel_workers_per_gather = 0"
node_start gpu || bail "start failed"
sql gpu "CREATE EXTENSION pg_sift" "CREATE TABLE heap (k int, v int) WITH (autovacuum_enabled = false)" "CREATE INDEX heap_col ON heap USING sift_col (k, v)" \
	"CREATE TABLE stored (k int, v int) USING sift_table WITH (autovacuum_enabled = false)" >/dev/null || bail "setup failed"
for from in 1 20001 40001; do
	for t in heap stored; do
		sql gpu "INSERT INTO $t SELECT i % 40, i FROM generate_series($from, $((from + 19999))) i" "VACUUM (FREEZE, ANALYZE) $t" >/dev/null || bail "load failed"
	done
done

# the merge of an index is asked for; that of a table needs rows that changed
sql gpu "UPDATE stored SET v = v WHERE v % 3 = 0" >/dev/null || bail "update failed"

line=$(sql gpu "SET sift.gpu = on" "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) SELECT count(*), sum(v) FROM heap WHERE v > 0" | sed -n 's/^ *GPU: //p')
if [[ $line == '' || $line == 'not used'* ]]; then
	[[ -z $required ]] || { plan 1; bail "no device ran the scan: $line"; }
	echo "1..0 # SKIP no Vulkan device: $line"; exit 0
fi

GATE=7300
lock=$((GATE + $(phase SIFT_F2_GATE_DEVICE_READ)))
parts() { sql gpu "SELECT count(*) FROM sift.parts('$1')"; }
plan 11
for case in "heap heap_col sift.merge('heap_col', true)" "stored stored sift.table_maintain('stored')"; do
	read -r t rel merge <<<"$case"
	before=$(parts "$rel")
	tap_tx_hold gpu gate "SELECT pg_advisory_lock($lock)"
	sql gpu "SET sift.gpu = on" "SET sift.test_phase_gate = $GATE" "SELECT count(*), sum(v) FROM $t WHERE v > 0" >"$TAPDIR/$t.out" 2>&1 &
	query=$!
	check "$t: the query waits after the device has read" tap_tx_wait_blocked gpu 1 advisory "$lock"
	sql gpu "SELECT $merge" >"$TAPDIR/$t.merge" 2>&1 || diag "merge: $(<"$TAPDIR/$t.merge")"
	check "$t: the parts merged meanwhile (from $before)" test "$(parts "$rel")" -lt "$before"
	tap_tx_release gate
	wait $query
	check "$t: each row is counted once" test "$(<"$TAPDIR/$t.out")" == "60000|1800030000"
done

# a query that fails while it holds the parts of the device gives them up, and its session goes on
lock=$((GATE + $(phase SIFT_F2_GATE_DEVICE_READ)))
tap_tx_hold gpu gate "SELECT pg_advisory_lock($lock)"
Q="SELECT count(*), sum(v) FROM heap WHERE v > 0;"
out=$(node_psql gpu -v ON_ERROR_STOP=0 2>&1 <<<"SET sift.gpu = on; SET sift.test_phase_gate = $GATE; SET lock_timeout = '100ms'; $Q SET sift.test_phase_gate = 0; $Q" | grep -oE 'lock timeout|^60000.*') # timeout-ok: the held lock forces a scan error before the same session retries
tap_tx_release gate
check "a scan that fails after the device has read leaves the session usable" test "$out" == $'lock timeout\n60000|1800030000'

# a top-N opens its scan, with its list of parts, before the device chooses its own
sql gpu "INSERT INTO heap SELECT i % 40, i FROM generate_series(60001, 80000) i" "VACUUM (FREEZE, ANALYZE) heap" >/dev/null || bail "load failed"
Q="SELECT string_agg(v::text, ',') FROM (SELECT v FROM heap ORDER BY v DESC LIMIT 5) x"
check "top-N: the device runs the scan" grep -q 'GPU: .*top-N kernel' <<<"$(sql gpu "SET sift.gpu = on" "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) SELECT v FROM heap ORDER BY v DESC LIMIT 5")"
lock=$((GATE + $(phase SIFT_F2_GATE_DEVICE_PLAN))) before=$(parts heap_col)
tap_tx_hold gpu gate "SELECT pg_advisory_lock($lock)"
sql gpu "SET sift.gpu = on" "SET sift.test_phase_gate = $GATE" "$Q" >"$TAPDIR/top.out" 2>&1 &
query=$!
check "top-N: the query waits before the device chooses its parts" tap_tx_wait_blocked gpu 1 advisory "$lock"
sql gpu "SELECT sift.merge('heap_col', true)" >/dev/null 2>&1
check "top-N: the parts merged meanwhile (from $before)" test "$(parts heap_col)" -lt "$before"
tap_tx_release gate
wait $query
out=$(<"$TAPDIR/top.out")
check "top-N: the best rows, and no error" test "$out" == "80000,79999,79998,79997,79996"
worker=$(pgrep -P "$(head -1 "$(dir gpu)/data/postmaster.pid")" -f 'sift gpu') && kill -TERM "$worker"
wait_for "! kill -0 ${worker:-0} 2>/dev/null" 10
finish
