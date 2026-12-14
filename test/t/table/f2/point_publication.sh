#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

G=7950
done_testing
node_init point 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off"
node_start point || bail "start failed"
sql point <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE items (id int PRIMARY KEY, v int) USING sift_table;
INSERT INTO items SELECT i, i FROM generate_series(1, 1024) i;
VACUUM (FREEZE) items;
UPDATE items SET v = v + 100 WHERE id = 42;
SQL
log=$(dir point)/reader.out
for gate in SIFT_F2_GATE_LOCATE_VISIBLE SIFT_F2_GATE_ROW_STATE; do
	lock=""
	[[ $gate != SIFT_F2_GATE_ROW_STATE ]] || lock="FOR UPDATE"
	tap_tx_hold point gate "SELECT pg_advisory_lock($((G + $(phase "$gate"))))"
	sql point "SET sift.test_phase_gate = $G" "SET client_min_messages = DEBUG1" "SET enable_seqscan = off" \
		"SELECT id, v FROM items WHERE id = 42 $lock" >"$log" 2>&1 &
	reader=$!
	tap_tx_wait_blocked point || bail "$gate did not block"
	locate_burst point items 16
	tap_tx_release gate
	wait "$reader" || bail "$gate failed"
	check "$gate returns the updated version once" test "$(grep -E '^[0-9]+[|]' "$log")" = '42|142'
	check "$gate uses one probe per lookup" grep -q 'sift locate: found=1 tid_requests=1 ' "$log"
	check "$gate never restarts for scope publications" test "$(grep -c 'sift locate restart' "$log")" = 0
done
sql point "SELECT sift._test_f2_scopes('items', 0, 2) FROM generate_series(1, 16)" >/dev/null || bail "scope churn"
sql point "SET client_min_messages = DEBUG1" "SET sift.test_phase_gate = $G" \
	"SELECT 'snapshot=' || (p.total_rows = 1024 AND p.manifest_version = m.manifest_version)::text
	 FROM sift._test_f2_plan_snapshot('items') p CROSS JOIN sift._test_f2_meta('items') m" \
	"SELECT 'scratch=' || count(*) FROM pg_backend_memory_contexts WHERE name = 'sift plan snapshot read'" \
	>"$log" 2>&1 || bail "snapshot failed"
check "snapshot reads the current directory" grep -qx 'snapshot=true' "$log"
check "scope references share the structural read" grep -q 'sift scope directory: guarded=1' "$log"
check "no snapshot scratch context remains" grep -qx 'scratch=0' "$log"
finish
