#!/usr/bin/env bash
# tap: pooled
# Parallel CREATE INDEX CONCURRENTLY over compressed slice staging while concurrent writers
# insert, update, and delete rows and an older REPEATABLE READ snapshot holds !tupleIsAlive
# rows open (exercising read_ended / SiftPendDelRec across partitioned staged slices).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 8
[[ -n ${SIFT_TESTING:-} ]] || { skip 8 "needs pg_sift_test"; finish; }

node_init bc 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_maintenance_workers = 2
min_parallel_table_scan_size = 0
sift.test_limits = 'par_range_granules=1'"
node_start bc || bail "start failed"

sql bc "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE events (id int, tenant_id int, status text, doc jsonb) WITH (parallel_workers = 2, autovacuum_enabled = false)" \
	"INSERT INTO events SELECT i, (i * 773) % 300 + 1, CASE WHEN i % 2 = 0 THEN 'open' ELSE 'closed' END, jsonb_build_object('kind', 'k-' || (i % 9), 'blob', repeat(md5(i::text), 40)) FROM generate_series(1, 30000) i" \
	"VACUUM (ANALYZE) events" >/dev/null || bail "setup failed"

# Hold an old REPEATABLE READ snapshot so deleted rows cannot be pruned and reach ambuild as !tupleIsAlive.
sess_open bc old
sess_say old "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM events WHERE tenant_id = 42; SELECT pg_advisory_lock(20983, 8); SELECT 'old_ready';"
wait_for "grep -qx old_ready $(dir bc)/old.out" 30 || bail "old snapshot not ready"

# Delete rows before CIC so ambuild scans !tupleIsAlive tuples and stages SiftPendDelRecs.
sql bc "DELETE FROM events WHERE id % 13 = 0" >/dev/null || bail "pre-cic delete failed"

sess_open bc cic
sess_say cic "LOAD 'pg_sift'; SET sift.test_build_gate = on; SET maintenance_work_mem = '4MB'; SET temp_file_limit = '0';" \
	"CREATE INDEX CONCURRENTLY events_cic_idx ON events USING sift_col (id, tenant_id, status, doc) WITH (key_order = 'tenant_id, id', paths = 'doc.kind text', track_changes = 'ctid');" \
	"SELECT 'STATS:' || ambuild_temp_bytes || '|' || ambuild_temp_files || '|' || (partitions >= 2) || '|' || (workers_launched > 0) || '|' || spilled_slices FROM sift._test_build_stats();" \
	"SELECT 'cic_done';"

# Concurrent DML while CIC runs, then release the old snapshot so CIC Phase 4 can complete.
build_waiting() {
	[[ $(sql bc "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory'
		AND classid = 20983 AND objid = 8 AND objsubid = 2 AND NOT granted") == 1 ]]
}
wait_for build_waiting 60 || bail "build gate not reached"
sql bc "UPDATE events SET status = 'paused' WHERE id % 17 = 0" \
	"INSERT INTO events SELECT 40000 + i, (i * 773) % 300 + 1, 'open', jsonb_build_object('kind', 'k-0', 'blob', repeat(md5(i::text), 40)) FROM generate_series(1, 1000) i" \
	"DELETE FROM events WHERE id BETWEEN 40501 AND 40800" >/dev/null || bail "dml failed"

sess_say old "COMMIT;"
sess_close old

wait_for "grep -qx cic_done $(dir bc)/cic.out" 60 || bail "cic did not finish"
CIC_STATS=$(grep -oE 'STATS:[0-9]+\|[0-9]+\|(true|false)\|(true|false)\|[0-9]+' "$(dir bc)/cic.out" | tail -n 1 | sed 's/^STATS://')
sess_close cic

check "parallel CIC used 0 temp bytes/files and >= 2 partitions with workers ($CIC_STATS)" \
	test "$CIC_STATS" = "0|0|true|true|0"
check "CIC index is valid" \
	test "$(sql bc "SELECT indisvalid FROM pg_index WHERE indexrelid = 'events_cic_idx'::regclass")" = "t"

CUR_HEAP=$(sql bc "SET enable_seqscan = on; SET enable_indexscan = off; SET enable_bitmapscan = off; SELECT count(*) || '|' || coalesce(sum(id), 0) FROM events WHERE tenant_id = 42 AND status = 'open'")
CUR_INDEX=$(sql bc "SET enable_seqscan = off; SET enable_indexscan = off; SET enable_bitmapscan = on; SELECT count(*) || '|' || coalesce(sum(id), 0) FROM events WHERE tenant_id = 42 AND status = 'open'")
check "current snapshot matches heap after concurrent deletes/updates/inserts ($CUR_INDEX == $CUR_HEAP)" test "$CUR_INDEX" = "$CUR_HEAP"

KEYS_CHECK=$(sql bc "SELECT sift._test_f2_check_keys('events_cic_idx') ~ ' exact$'")
check "keys invariant exact across partitions" test "$KEYS_CHECK" = "t"

VERIFIED=$(sql bc "SELECT sift.col_verify('events_cic_idx', true) IS NOT NULL")
check "sift.col_verify passes" test "$VERIFIED" = "t"

sql bc "VACUUM events" >/dev/null || bail "vacuum failed"
VAC_INDEX=$(sql bc "SET enable_seqscan = off; SET enable_indexscan = off; SET enable_bitmapscan = on; SELECT count(*) || '|' || coalesce(sum(id), 0) FROM events WHERE tenant_id = 42 AND status = 'open'")
check "after VACUUM index still matches heap ($VAC_INDEX == $CUR_HEAP)" test "$VAC_INDEX" = "$CUR_HEAP"

# Overflow spill CIC with 1MB maintenance_work_mem
sql bc "SET maintenance_work_mem = '1MB'" \
	"CREATE INDEX CONCURRENTLY events_cic_spill_idx ON events USING sift_col (id, tenant_id, status, doc) WITH (key_order = 'tenant_id, id', paths = 'doc.kind text')" >/dev/null || bail "spill cic failed"
SPILL_VALID=$(sql bc "SELECT indisvalid FROM pg_index WHERE indexrelid = 'events_cic_spill_idx'::regclass")
check "spilled parallel CIC index is valid" test "$SPILL_VALID" = "t"

CUR_SPILL=$(sql bc "SET enable_seqscan = off; SET enable_indexscan = off; SET enable_bitmapscan = on; SELECT count(*) || '|' || coalesce(sum(id), 0) FROM events WHERE tenant_id = 42 AND status = 'open'")
check "spilled parallel CIC matches heap ($CUR_SPILL == $CUR_HEAP)" test "$CUR_SPILL" = "$CUR_HEAP"

finish
