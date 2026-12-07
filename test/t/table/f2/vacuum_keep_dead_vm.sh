#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 26
node_init primary 0 "shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
autovacuum = off
max_parallel_workers_per_gather = 0"
node_start primary || bail "start failed"
sql primary "CREATE EXTENSION pg_sift_test CASCADE" "CREATE EXTENSION pgstattuple" >/dev/null || bail "extension setup failed"

via_index() {
	sql primary "SET enable_seqscan = off" "SET enable_bitmapscan = off" "$@"
}
via_table() {
	sql primary "SET enable_indexscan = off" "SET enable_indexonlyscan = off" "SET enable_bitmapscan = off" "$1"
}
count_rows() {
	echo "SELECT count(*) FROM (SELECT id FROM $1 WHERE id > 0 OFFSET 0) s"
}
index_count() {
	sql primary "SELECT tuple_count + dead_tuple_count FROM pgstattuple('${1}_id')"
}
problems() {
	sql primary "SELECT count(*) FROM sift.check('$1')"
}
inspect_ios() {
	via_index "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) $(count_rows "$1")"
}
ios() {
	inspect_ios "$1" | grep -q "Index Only Scan using ${1}_id"
}

sql primary "CREATE TABLE vm_off (id int) USING sift_table" "CREATE UNIQUE INDEX vm_off_id ON vm_off (id)" \
	"INSERT INTO vm_off SELECT g FROM generate_series(1, 1200) g" "VACUUM vm_off" >/dev/null || bail "visibility map setup failed"
check "VACUUM publishes the map before deletes" test "$(inspect_ios vm_off | sed -n 's/.*Heap Fetches: //p')" -lt 1200
sql primary "DELETE FROM vm_off WHERE id <= 300" "VACUUM (INDEX_CLEANUP OFF, TRUNCATE OFF) vm_off" >/dev/null || bail "index cleanup off failed"
check "the planner uses an index-only scan" ios vm_off
check "the scan consults the table for dead TIDs" test "$(via_index "$(count_rows vm_off)")" = 900
check "index cleanup off retains the dead index entries" test "$(index_count vm_off)" = 1200
check "the visibility-map case passes storage checks" test "$(problems vm_off)" = 0

sql primary "CREATE TABLE tail_off (id int, pad text) USING sift_table" "CREATE UNIQUE INDEX tail_off_id ON tail_off (id)" \
	"INSERT INTO tail_off SELECT g, md5(g::text) FROM generate_series(1, 20000) g" "VACUUM FREEZE tail_off" \
	"INSERT INTO tail_off SELECT g, md5(g::text) FROM generate_series(20001, 26000) g" "VACUUM FREEZE tail_off" \
	"DELETE FROM tail_off WHERE id <= 20000" "VACUUM (TRUNCATE OFF) tail_off" \
	"DELETE FROM tail_off WHERE id <= 23000" "VACUUM (INDEX_CLEANUP OFF, TRUNCATE ON) tail_off" >/dev/null || bail "tail relocation failed"
check "truncating vacuum retains the dead rows for cleanup" test "$(sql primary "SELECT dead_rows FROM sift.status('tail_off')")" = 3000
check "truncating vacuum preserves index-only scan results" test "$(via_index "$(count_rows tail_off)")" = 3000
sql primary "VACUUM (INDEX_CLEANUP ON) tail_off" >/dev/null || bail "tail index cleanup failed"
check "tail vacuum removes all stale B-tree entries" test "$(index_count tail_off)" = 3000
check "the planner uses an index-only scan after tail vacuum" ios tail_off
check "index-only scans return the 3000 live rows" test "$(via_index "$(count_rows tail_off)")" = 3000
check "the tail relocation case passes storage checks" test "$(problems tail_off)" = 0

sql primary "SET sift.test_limits = 'f2_granule_rows=256,l0_slab_flush_rows=128'" \
	"CREATE TABLE ttl_off (id int, at timestamptz NOT NULL) USING sift_table" "CREATE UNIQUE INDEX ttl_off_id ON ttl_off (id)" \
	"SELECT sift.set_ttl('ttl_off', 'at', interval '1 day')" \
	"INSERT INTO ttl_off SELECT g, now() - CASE WHEN g <= 400 THEN interval '2 days' ELSE interval '1 hour' END FROM generate_series(1, 1000) g" \
	"INSERT INTO ttl_off SELECT g, now() FROM generate_series(1001, 2000) g" "DELETE FROM ttl_off WHERE id BETWEEN 501 AND 800" \
	"VACUUM (INDEX_CLEANUP OFF, TRUNCATE OFF) ttl_off" "SELECT sift.set_ttl('ttl_off', 'at', NULL)" >/dev/null || bail "TTL pass failed"
check "TTL removes 400 expired rows and preserves 1300 live rows" test "$(via_table "$(count_rows ttl_off)")" = 1300
check "TTL preserves index-only scan results with cleanup off" test "$(via_index "$(count_rows ttl_off)")" = 1300
check "the TTL cut keeps the deleted rows for index cleanup" test "$(sql primary "SELECT dead_rows FROM sift.status('ttl_off')")" = 300
node_stop primary
node_start primary || bail "restart before TTL index cleanup failed"
sql primary "VACUUM (INDEX_CLEANUP ON) ttl_off" >/dev/null || bail "TTL index cleanup failed"
check "TTL vacuum sweeps the orphan B-tree entries" test "$(index_count ttl_off)" = 1300
check "the planner uses an index-only scan after TTL vacuum" ios ttl_off
check "index-only scans agree with the table after TTL vacuum" test "$(via_index "$(count_rows ttl_off)")" = 1300
check "the TTL case passes storage checks" test "$(problems ttl_off)" = 0

aborted_xid=$(sql primary "CREATE TABLE freeze_off (id int, pad text) USING sift_table" "CREATE UNIQUE INDEX freeze_off_id ON freeze_off (id)" \
	"BEGIN" "SAVEPOINT sp" "INSERT INTO freeze_off SELECT g, md5(g::text) FROM generate_series(1, 5800) g" \
	"SELECT DISTINCT xmin FROM freeze_off" "ROLLBACK TO sp" "COMMIT") || bail "aborted insert setup failed"
check "the aborted subtransaction left immutable rows" test "$(sql primary "SELECT count(*) > 0 FROM sift.parts('freeze_off') WHERE kind = 'immutable' AND unfrozen")" = t
sql primary "SELECT pg_current_xact_id()" "VACUUM (INDEX_CLEANUP OFF, FREEZE, TRUNCATE OFF) freeze_off" >/dev/null || bail "freezing aborted inserts failed"
check "all immutable rows freeze and relfrozenxid advances" test "$(sql primary \
	"SELECT bool_and(NOT unfrozen) AND (SELECT age(relfrozenxid) < age('$aborted_xid'::xid) FROM pg_class WHERE oid = 'freeze_off'::regclass) FROM sift.parts('freeze_off') WHERE kind = 'immutable'")" = t
check "aborted rows remain invisible through a sequential scan" test "$(via_table "$(count_rows freeze_off)")" = 0
check "aborted rows remain invisible through an index scan" test "$(via_index "SET enable_indexonlyscan = off" "$(count_rows freeze_off)")" = 0
check "the planner uses an index-only scan for the frozen table" ios freeze_off
check "aborted rows remain invisible through an index-only scan" test "$(via_index "$(count_rows freeze_off)")" = 0
sql primary "VACUUM (INDEX_CLEANUP ON) freeze_off" >/dev/null || bail "aborted insert index cleanup failed"
check "index cleanup removes aborted entries" test "$(index_count freeze_off)" = 0
check "the freeze case passes storage checks" test "$(problems freeze_off)" = 0
finish
