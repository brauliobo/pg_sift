#!/usr/bin/env bash
# Cross-format REINDEX CONCURRENTLY trigger discovery and preservation:
# F2 -> F1 and F1 -> F2 swaps, F1 statement-key concurrent reindex,
# disabled trigger across swap with VACUUM repair, and concurrent UPDATE/DELETE
# parity during the ready-copy interval and after swap.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 28
[[ -n ${SIFT_TESTING:-} ]] || { skip 28 "needs pg_sift_test"; finish; }

node_init n 42 "autovacuum = off
shared_preload_libraries = 'pg_sift'
max_worker_processes = 4
max_parallel_workers = 2
sift.async_maintenance = off
sift.maintenance_naptime = 200
sift.max_maint_workers = 2"
node_start n || bail "start failed"
sql n "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "extension setup failed"

sql n "CREATE FUNCTION same_rows(tbl regclass) RETURNS text LANGUAGE plpgsql AS \$\$
DECLARE idx_rows text; heap_rows text;
BEGIN
	SET LOCAL enable_seqscan = off; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = on;
	EXECUTE format('SELECT coalesce(string_agg(r::text, '','' ORDER BY id), '''') FROM (SELECT id, tenant_id, value_num FROM %s WHERE tenant_id >= 1) r', tbl) INTO idx_rows;
	SET LOCAL enable_seqscan = on; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = off;
	EXECUTE format('SELECT coalesce(string_agg(r::text, '','' ORDER BY id), '''') FROM (SELECT id, tenant_id, value_num FROM %s WHERE tenant_id >= 1) r', tbl) INTO heap_rows;
	RETURN CASE WHEN idx_rows = heap_rows THEN 'same' ELSE 'DIFFERENT' END;
END \$\$" >/dev/null || bail "helper setup failed"

idx_major() { sql n "SELECT major FROM sift.index_format('$1')"; }
trig_summary() {
	sql n "SELECT count(*) || '|' || coalesce(bool_and((tgtype & 1) = 1), false) || '|' || coalesce(bool_or((tgtype & 24) = 24), false)
		FROM pg_trigger t
		JOIN pg_depend d ON d.refclassid = 'pg_trigger'::regclass AND d.refobjid = t.oid
			AND d.classid = 'pg_class'::regclass AND d.objid = '$2'::regclass AND d.deptype = 'n'
		WHERE t.tgrelid = '$1'::regclass AND t.tgfoid = 'sift.col_track_old_rows'::regproc AND t.tgenabled = 'A'"
}
orphan_trigs() {
	sql n "SELECT count(*) FROM pg_trigger t
		WHERE t.tgrelid = '$1'::regclass AND t.tgfoid = 'sift.col_track_old_rows'::regproc
			AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.refclassid = 'pg_trigger'::regclass AND d.refobjid = t.oid AND d.classid = 'pg_class'::regclass)"
}
track_state() { sql n "SELECT triggers || '|' || complete || '|' || heap_free FROM sift.col_tracking('$1')"; }
enable_always_all() {
	sql n "DO \$\$ DECLARE r record; BEGIN FOR r IN SELECT tgname FROM pg_trigger WHERE tgrelid = '$1'::regclass AND tgfoid = 'sift.col_track_old_rows'::regproc LOOP EXECUTE format('ALTER TABLE %s ENABLE ALWAYS TRIGGER %I', '$1'::regclass, r.tgname); END LOOP; END \$\$"
}
same_rows() { sql n "SELECT same_rows('$1')"; }

# 1. Both swap directions (F2 -> F1 -> F2 -> F2) with concurrent UPDATE/DELETE during ready-copy interval.
sql n \
	"CREATE TABLE facts (id int PRIMARY KEY, tenant_id int NOT NULL, value_num int NOT NULL)" \
	"INSERT INTO facts SELECT i, (i % 10) + 1, i * 3 FROM generate_series(1, 600) i" \
	"SET sift.test_create_format1 = off" \
	"CREATE INDEX facts_idx ON facts USING sift_col (id, tenant_id, value_num) WITH (track_changes = 'ctid')" \
	>/dev/null || bail "facts setup failed"

check "facts starts Format 2 with 1 combined row trigger and heap_free" \
	test "$(idx_major facts_idx)" == "2" -a "$(trig_summary facts facts_idx)" == "1|true|true" -a "$(track_state facts_idx)" == "true|true|true"

# F2 -> F1 concurrent reindex while holding a snapshot so UPDATE/DELETE runs during the ready-copy interval.
sess_open n h1
sess_say h1 "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM facts; SELECT 'h1_ready';"
wait_for "grep -qx h1_ready $(dir n)/h1.out" 50 || bail "h1 snapshot not ready"

sql n "SET sift.test_create_format1 = on" "REINDEX INDEX CONCURRENTLY facts_idx" >/dev/null 2>&1 &
ric_pid=$!
has_ready_copy() { [[ $(sql n "SELECT count(*) FROM pg_index WHERE indrelid = 'facts'::regclass AND indisready AND NOT indisvalid") -ge 1 ]]; }
check "F2 -> F1 reaches ready-copy interval" wait_for has_ready_copy 50

sql n \
	"UPDATE facts SET value_num = value_num + 11 WHERE id % 13 = 0" \
	"DELETE FROM facts WHERE id % 17 = 0" \
	"INSERT INTO facts VALUES (601, 2, 9001)" >/dev/null || bail "ready-copy DML failed (F2 -> F1)"

sess_say h1 "COMMIT;"
sess_close h1
wait "$ric_pid" || bail "F2 -> F1 REINDEX CONCURRENTLY failed"

check "F2 -> F1 leaves Format 1, 2 row triggers, 0 orphans" \
	test "$(idx_major facts_idx)" == "1" -a "$(trig_summary facts facts_idx)" == "2|true|false" -a "$(orphan_trigs facts)" == "0"
check "F2 -> F1 parity holds before VACUUM" test "$(same_rows facts)" == "same"
sql n "VACUUM facts" >/dev/null || bail "VACUUM after F2 -> F1 failed"
check "VACUUM after F2 -> F1 completes log and enables heap_free" test "$(track_state facts_idx)" == "true|true|true"

sql n \
	"UPDATE facts SET value_num = value_num + 7 WHERE id % 19 = 0" \
	"DELETE FROM facts WHERE id % 23 = 0" >/dev/null || bail "post-swap DML failed (F2 -> F1)"
check "F2 -> F1 parity holds after VACUUM and post-swap DML" test "$(same_rows facts)" == "same"

# F1 -> F2 concurrent reindex (reverse leg) with UPDATE/DELETE during ready-copy interval.
sess_open n h2
sess_say h2 "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM facts; SELECT 'h2_ready';"
wait_for "grep -qx h2_ready $(dir n)/h2.out" 50 || bail "h2 snapshot not ready"

sql n "SET sift.test_create_format1 = off" "REINDEX INDEX CONCURRENTLY facts_idx" >/dev/null 2>&1 &
ric_pid=$!
check "F1 -> F2 reaches ready-copy interval" wait_for has_ready_copy 50

sql n \
	"UPDATE facts SET value_num = value_num + 5 WHERE id % 11 = 0" \
	"DELETE FROM facts WHERE id % 29 = 0" \
	"INSERT INTO facts VALUES (602, 3, 9002)" >/dev/null || bail "ready-copy DML failed (F1 -> F2)"

sess_say h2 "COMMIT;"
sess_close h2
wait "$ric_pid" || bail "F1 -> F2 REINDEX CONCURRENTLY failed"

check "F1 -> F2 leaves Format 2, 1 combined row trigger, 0 orphans" \
	test "$(idx_major facts_idx)" == "2" -a "$(trig_summary facts facts_idx)" == "1|true|true" -a "$(orphan_trigs facts)" == "0"
sql n "SELECT sift._test_f2_track_seal_step('facts_idx', true, NULL)" >/dev/null || bail "F1 -> F2 seal step failed"
check "F1 -> F2 seals to heap_free" test "$(track_state facts_idx)" == "true|true|true"

sql n \
	"UPDATE facts SET value_num = value_num + 3 WHERE id % 31 = 0" \
	"DELETE FROM facts WHERE id % 37 = 0" >/dev/null || bail "post-swap DML failed (F1 -> F2)"
check "F1 -> F2 parity holds after ready-copy and post-swap DML" test "$(same_rows facts)" == "same"

# F2 -> F2 concurrent reindex (reuses origin trigger via copy_trigger metapage witness) with ready-copy DML.
f2_trig_before=$(sql n "SELECT t.oid FROM pg_trigger t JOIN pg_depend d ON d.refclassid = 'pg_trigger'::regclass AND d.refobjid = t.oid AND d.classid = 'pg_class'::regclass AND d.objid = 'facts_idx'::regclass AND d.deptype = 'n' WHERE t.tgrelid = 'facts'::regclass AND t.tgfoid = 'sift.col_track_old_rows'::regproc")
sess_open n h3
sess_say h3 "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM facts; SELECT 'h3_ready';"
wait_for "grep -qx h3_ready $(dir n)/h3.out" 50 || bail "h3 snapshot not ready"

sql n "SET sift.test_create_format1 = off" "REINDEX INDEX CONCURRENTLY facts_idx" >/dev/null 2>&1 &
ric_pid=$!
check "F2 -> F2 reaches ready-copy interval" wait_for has_ready_copy 50

sql n \
	"UPDATE facts SET value_num = value_num + 13 WHERE id % 41 = 0" \
	"DELETE FROM facts WHERE id % 43 = 0" \
	"INSERT INTO facts VALUES (603, 4, 9003)" >/dev/null || bail "ready-copy DML failed (F2 -> F2)"

sess_say h3 "COMMIT;"
sess_close h3
wait "$ric_pid" || bail "F2 -> F2 REINDEX CONCURRENTLY failed"

f2_trig_after=$(sql n "SELECT t.oid FROM pg_trigger t JOIN pg_depend d ON d.refclassid = 'pg_trigger'::regclass AND d.refobjid = t.oid AND d.classid = 'pg_class'::regclass AND d.objid = 'facts_idx'::regclass AND d.deptype = 'n' WHERE t.tgrelid = 'facts'::regclass AND t.tgfoid = 'sift.col_track_old_rows'::regproc")
check "F2 -> F2 reuses origin trigger OID with 0 orphans" \
	test "$f2_trig_after" == "$f2_trig_before" -a "$(orphan_trigs facts)" == "0"
check "F2 -> F2 preserves sealed heap_free witness across swap" test "$(track_state facts_idx)" == "true|true|true"
sql n \
	"UPDATE facts SET value_num = value_num + 2 WHERE id % 47 = 0" \
	"DELETE FROM facts WHERE id % 53 = 0" >/dev/null || bail "post-swap DML failed (F2 -> F2)"
check "F2 -> F2 parity holds after ready-copy and post-swap DML" test "$(same_rows facts)" == "same"

# 2. F1 statement-key (track_changes = 'id') concurrent reindex: F1 -> F1 and F1 -> F2.
sql n \
	"CREATE TABLE orders (id int PRIMARY KEY, tenant_id int NOT NULL, value_num int NOT NULL)" \
	"INSERT INTO orders SELECT i, (i % 8) + 1, i * 5 FROM generate_series(1, 600) i" \
	"SET sift.test_create_format1 = on" \
	"CREATE INDEX orders_idx ON orders USING sift_col (id, tenant_id, value_num) WITH (track_changes = 'id')" \
	>/dev/null || bail "orders setup failed"

stmt_trigs_before=$(sql n "SELECT string_agg(t.oid::text, ',' ORDER BY t.oid) FROM pg_trigger t JOIN pg_depend d ON d.refclassid = 'pg_trigger'::regclass AND d.refobjid = t.oid AND d.classid = 'pg_class'::regclass AND d.objid = 'orders_idx'::regclass AND d.deptype = 'n' WHERE t.tgrelid = 'orders'::regclass AND t.tgfoid = 'sift.col_track_old_rows'::regproc")
check "orders starts Format 1 with 2 statement triggers and heap_free" \
	test "$(idx_major orders_idx)" == "1" -a "$(trig_summary orders orders_idx)" == "2|false|false" -a "$(track_state orders_idx)" == "true|true|true"

sql n "SET sift.test_create_format1 = on" "REINDEX INDEX CONCURRENTLY orders_idx" >/dev/null || bail "F1 statement-key REINDEX failed"
stmt_trigs_after=$(sql n "SELECT string_agg(t.oid::text, ',' ORDER BY t.oid) FROM pg_trigger t JOIN pg_depend d ON d.refclassid = 'pg_trigger'::regclass AND d.refobjid = t.oid AND d.classid = 'pg_class'::regclass AND d.objid = 'orders_idx'::regclass AND d.deptype = 'n' WHERE t.tgrelid = 'orders'::regclass AND t.tgfoid = 'sift.col_track_old_rows'::regproc")
check "F1 statement-key REINDEX CONCURRENTLY reuses both statement triggers with 0 orphans" \
	test "$stmt_trigs_after" == "$stmt_trigs_before" -a "$(trig_summary orders orders_idx)" == "2|false|false" -a "$(orphan_trigs orders)" == "0"

sql n "VACUUM orders" >/dev/null || bail "VACUUM orders failed"
check "VACUUM after F1 statement-key REINDEX restores heap_free" test "$(track_state orders_idx)" == "true|true|true"
sql n \
	"UPDATE orders SET value_num = value_num + 9 WHERE id % 13 = 0" \
	"DELETE FROM orders WHERE id % 17 = 0" >/dev/null || bail "orders F1 DML failed"
check "orders F1 statement-key parity holds after swap and DML" test "$(same_rows orders)" == "same"

sql n "SET sift.test_create_format1 = off" "REINDEX INDEX CONCURRENTLY orders_idx" >/dev/null || bail "F1 statement-key -> F2 REINDEX failed"
check "F1 statement-key -> F2 switches to Format 2 with 1 combined row trigger and 0 orphans" \
	test "$(idx_major orders_idx)" == "2" -a "$(trig_summary orders orders_idx)" == "1|true|true" -a "$(orphan_trigs orders)" == "0"
sql n "SELECT sift._test_f2_track_seal_step('orders_idx', true, NULL)" >/dev/null || bail "orders F2 seal failed"
sql n \
	"UPDATE orders SET value_num = value_num + 4 WHERE id % 19 = 0" \
	"DELETE FROM orders WHERE id % 23 = 0" >/dev/null || bail "orders F2 DML failed"
check "orders F1 statement-key -> F2 seals and preserves parity" \
	test "$(track_state orders_idx)" == "true|true|true" -a "$(same_rows orders)" == "same"

# 3. Disabled trigger during swap + VACUUM repair must not allow premature heap-free reads (F1 and F2).
sql n \
	"CREATE TABLE events (id int PRIMARY KEY, tenant_id int NOT NULL, value_num int NOT NULL)" \
	"INSERT INTO events SELECT i, (i % 6) + 1, i * 2 FROM generate_series(1, 500) i" \
	"SET sift.test_create_format1 = on" \
	"CREATE INDEX events_idx ON events USING sift_col (id, tenant_id, value_num) WITH (track_changes = 'ctid')" \
	"ALTER TABLE events DISABLE TRIGGER ALL" \
	"DELETE FROM events WHERE id % 11 = 0" \
	"UPDATE events SET value_num = value_num + 100 WHERE id % 13 = 0" \
	>/dev/null || bail "events disabled setup failed"

check "F1 with disabled trigger is not heap_free before swap" test "$(track_state events_idx)" == "false|true|false"
sql n "SET sift.test_create_format1 = on" "REINDEX INDEX CONCURRENTLY events_idx" >/dev/null || bail "F1 disabled REINDEX failed"
sql n "VACUUM events" >/dev/null || bail "VACUUM events failed"
check "F1 disabled trigger stays not heap_free across swap and VACUUM" \
	test "$(sql n "SELECT heap_free FROM sift.col_tracking('events_idx')")" == "f"
check "F1 disabled trigger still matches heap after swap and VACUUM" test "$(same_rows events)" == "same"

enable_always_all events >/dev/null || bail "F1 re-enable failed"
sql n "VACUUM events" >/dev/null || bail "F1 VACUUM after re-enable failed"
check "F1 re-enabled trigger recovers heap_free after VACUUM with parity" \
	test "$(track_state events_idx)" == "true|true|true" -a "$(same_rows events)" == "same"

sql n \
	"CREATE TABLE docs (id int PRIMARY KEY, tenant_id int NOT NULL, value_num int NOT NULL)" \
	"INSERT INTO docs SELECT i, (i % 6) + 1, i * 2 FROM generate_series(1, 500) i" \
	"SET sift.test_create_format1 = off" \
	"CREATE INDEX docs_idx ON docs USING sift_col (id, tenant_id, value_num) WITH (track_changes = 'ctid')" \
	"ALTER TABLE docs DISABLE TRIGGER ALL" \
	"DELETE FROM docs WHERE id % 11 = 0" \
	"UPDATE docs SET value_num = value_num + 100 WHERE id % 13 = 0" \
	>/dev/null || bail "docs disabled setup failed"

check "F2 with disabled trigger is not heap_free before swap" test "$(track_state docs_idx)" == "false|false|false"
sql n "SET sift.test_create_format1 = off" "REINDEX INDEX CONCURRENTLY docs_idx" >/dev/null || bail "F2 disabled REINDEX failed"
sql n "VACUUM docs" "SELECT sift._test_f2_track_seal_step('docs_idx', true, NULL)" >/dev/null || bail "docs VACUUM/seal failed"
check "F2 disabled trigger stays not heap_free across swap, VACUUM and seal_step" \
	test "$(sql n "SELECT heap_free FROM sift.col_tracking('docs_idx')")" == "f"
check "F2 disabled trigger still matches heap after swap and VACUUM" test "$(same_rows docs)" == "same"

enable_always_all docs >/dev/null || bail "F2 re-enable failed"
sql n "VACUUM docs" "SELECT sift._test_f2_track_seal_step('docs_idx', true, NULL)" >/dev/null || bail "docs seal after re-enable failed"
check "F2 re-enabled trigger recovers heap_free after seal_step with parity" \
	test "$(track_state docs_idx)" == "true|true|true" -a "$(same_rows docs)" == "same"

finish
