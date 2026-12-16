#!/usr/bin/env bash
# F2 -> F1 and F1 -> F1 REINDEX INDEX CONCURRENTLY with track_changes = 'ctid', plus VACUUM self-healing of missing/orphaned triggers.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 19

node_init n 40 "autovacuum = off
sift.async_maintenance = off
sift.maintenance_naptime = 200"
node_start n || bail "start failed"
sql n "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "extension setup failed"

sql n \
	"CREATE TABLE pairs (member_id int NOT NULL, parent_id int NOT NULL, PRIMARY KEY (member_id, parent_id))" \
	"INSERT INTO pairs SELECT i, (i % 10) + 1 FROM generate_series(1, 500) i" \
	"SET sift.test_create_format1 = off" \
	"CREATE INDEX pairs_idx ON pairs USING sift_col (member_id, parent_id) WITH (track_changes = 'ctid')" \
	>/dev/null || bail "setup failed"

# Helpers to inspect trigger ownership and orphan counts on pairs.
idx_oid() { sql n "SELECT 'pairs_idx'::regclass::oid"; }
idx_major() { sql n "SELECT major FROM sift.index_format('pairs_idx')"; }
owned_trigs() {
	sql n "SELECT count(*) FROM pg_trigger t JOIN pg_depend d ON d.refclassid = 'pg_trigger'::regclass AND d.refobjid = t.oid AND d.classid = 'pg_class'::regclass AND d.objid = 'pairs_idx'::regclass AND d.deptype = 'n' WHERE t.tgrelid = 'pairs'::regclass AND t.tgfoid = 'sift.col_track_old_rows'::regproc AND t.tgenabled = 'A'"
}
orphan_trigs() {
	sql n "SELECT count(*) FROM pg_trigger t WHERE t.tgrelid = 'pairs'::regclass AND t.tgfoid = 'sift.col_track_old_rows'::regproc AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.refclassid = 'pg_trigger'::regclass AND d.refobjid = t.oid AND d.classid = 'pg_class'::regclass)"
}
arg_trigs() {
	sql n "SELECT count(*) FROM pg_trigger t WHERE t.tgrelid = 'pairs'::regclass AND t.tgfoid = 'sift.col_track_old_rows'::regproc AND pg_get_triggerdef(t.oid) LIKE '%''$1''%'"
}
conn_stamp() { sql n "SELECT stamp FROM sift.col_connection_state('pairs_idx')"; }
conn_records() { sql n "SELECT coalesce(records, 0) FROM sift.col_connection_state('pairs_idx')"; }

oid_f2=$(idx_oid)
check "initial index is Format 2 with 1 track trigger" test "$(idx_major)" == 2 -a "$(owned_trigs)" == 1

# 1. F2 -> F1 REINDEX INDEX CONCURRENTLY
sql n "SET sift.test_create_format1 = on" "REINDEX INDEX CONCURRENTLY pairs_idx" >/dev/null || bail "F2 -> F1 REINDEX CONCURRENTLY failed"
oid_f1=$(idx_oid)
check "F2 -> F1 REINDEX CONCURRENTLY switches to Format 1 with new OID" test "$(idx_major)" == 1 -a "$oid_f1" != "$oid_f2"
check "F2 -> F1 leaves 2 valid triggers targeting the new OID" test "$(owned_trigs)" == 2 -a "$(arg_trigs "$oid_f1")" == 2
check "F2 -> F1 leaves zero orphaned triggers or references to old OID" test "$(orphan_trigs)" == 0 -a "$(arg_trigs "$oid_f2")" == 0

# Attach a scope index so pairs_idx serves as its pair journal (enabling col_connection_state).
sql n \
	"CREATE TABLE items (id int PRIMARY KEY, member_id int NOT NULL, val int NOT NULL)" \
	"INSERT INTO items SELECT i, (i % 500) + 1, i % 97 FROM generate_series(1, 2000) i" \
	"CREATE INDEX items_scope ON items USING sift_col (id, member_id, val) WITH (scope = 'parent: member_id -> pairs(member_id, parent_id)')" \
	>/dev/null || bail "scope setup failed"

sql n "VACUUM pairs" >/dev/null || bail "VACUUM after F2 -> F1 failed"
check "VACUUM after F2 -> F1 transitions connection state to ok" test "$(conn_stamp)" == "ok"

rec_before=$(conn_records)
sql n \
	"INSERT INTO pairs VALUES (501, 1)" \
	"UPDATE pairs SET parent_id = parent_id + 1 WHERE member_id = 10" \
	"DELETE FROM pairs WHERE member_id = 20" >/dev/null || bail "DML after F2 -> F1 failed"
rec_after=$(conn_records)
check "DML after F2 -> F1 appends records to the pair journal" test "$rec_after" -gt "$rec_before"

# 2. F1 -> F1 REINDEX INDEX CONCURRENTLY
sql n "REINDEX INDEX CONCURRENTLY pairs_idx" >/dev/null || bail "F1 -> F1 REINDEX CONCURRENTLY failed"
oid_f1_b=$(idx_oid)
check "F1 -> F1 REINDEX CONCURRENTLY keeps Format 1 with new OID" test "$(idx_major)" == 1 -a "$oid_f1_b" != "$oid_f1"
check "F1 -> F1 leaves 2 valid triggers owned by the new index and zero orphans" test "$(owned_trigs)" == 2 -a "$(orphan_trigs)" == 0

sql n "VACUUM pairs" >/dev/null || bail "VACUUM after F1 -> F1 failed"
check "VACUUM after F1 -> F1 transitions connection state to ok" test "$(conn_stamp)" == "ok"

rec_before=$(conn_records)
sql n \
	"INSERT INTO pairs VALUES (502, 2)" \
	"UPDATE pairs SET parent_id = parent_id + 1 WHERE member_id = 30" \
	"DELETE FROM pairs WHERE member_id = 40" >/dev/null || bail "DML after F1 -> F1 failed"
rec_after=$(conn_records)
check "DML after F1 -> F1 appends records to the pair journal" test "$rec_after" -gt "$rec_before"

# 3. Simulate an already-orphaned trigger state from an earlier RC11 REINDEX CONCURRENTLY.
# Detach the triggers in pg_depend so they become orphaned triggers and pairs_idx has none.
sql n "DELETE FROM pg_depend WHERE classid = 'pg_class'::regclass AND objid = 'pairs_idx'::regclass AND refclassid = 'pg_trigger'::regclass" >/dev/null || bail "simulate orphan failed"
check "simulated broken state has zero owned triggers, orphaned triggers present, and log not complete" \
	test "$(owned_trigs)" == 0 -a "$(orphan_trigs)" -gt 0 -a "$(conn_stamp)" == "log not complete"

# Enable async maintenance so VACUUM's SIFT_WK_COL_TRACK / orphan worker can re-arm outside PROC_IN_VACUUM.
sql n "ALTER SYSTEM SET sift.async_maintenance = on" "SELECT pg_reload_conf()" >/dev/null || bail "reload failed"
sql n "VACUUM pairs" >/dev/null || bail "VACUUM self-heal failed"

check "VACUUM self-heals: drops orphaned triggers" wait_for 'test "$(orphan_trigs)" == 0' 100
check "VACUUM self-heals: re-arms 2 valid triggers targeting current index OID" wait_for 'test "$(owned_trigs)" == 2 -a "$(arg_trigs "$oid_f1_b")" == 2' 100
check "VACUUM self-heals: transitions connection state to ok" wait_for 'test "$(conn_stamp)" == "ok"' 100

rec_before=$(conn_records)
sql n \
	"INSERT INTO pairs VALUES (503, 3)" \
	"UPDATE pairs SET parent_id = parent_id + 1 WHERE member_id = 50" \
	"DELETE FROM pairs WHERE member_id = 60" >/dev/null || bail "DML after VACUUM self-heal failed"
rec_after=$(conn_records)
check "DML after VACUUM self-heal appends records to the pair journal" test "$rec_after" -gt "$rec_before"

# 4. Simulate an already-broken RC11 F2 -> F1 index whose pg_depend still points to a single F2 HEAR_BOTH trigger.
sql n \
	"BEGIN" \
	"DELETE FROM pg_depend WHERE classid = 'pg_class'::regclass AND objid = 'pairs_idx'::regclass AND refclassid = 'pg_trigger'::regclass" \
	"CREATE TRIGGER sift_track_legacy_f2 AFTER DELETE OR UPDATE ON pairs FOR EACH ROW EXECUTE FUNCTION sift.col_track_old_rows('999999')" \
	"ALTER TABLE pairs ENABLE ALWAYS TRIGGER sift_track_legacy_f2" \
	"INSERT INTO pg_depend (classid, objid, objsubid, refclassid, refobjid, refobjsubid, deptype) SELECT 'pg_class'::regclass, 'pairs_idx'::regclass, 0, 'pg_trigger'::regclass, oid, 0, 'n' FROM pg_trigger WHERE tgrelid = 'pairs'::regclass AND tgname = 'sift_track_legacy_f2'" \
	"COMMIT" \
	>/dev/null || bail "simulate RC11 wrong-shape trigger failed"
check "simulated RC11 F2-shape state is stuck at log not complete" test "$(owned_trigs)" == 1 -a "$(conn_stamp)" == "log not complete"

sql n "VACUUM pairs" >/dev/null || bail "VACUUM self-heal of wrong-shape trigger failed"
check "VACUUM self-heals wrong-shape trigger: replaces with 2 valid F1 triggers" wait_for 'test "$(owned_trigs)" == 2 -a "$(arg_trigs "$oid_f1_b")" == 2 -a "$(orphan_trigs)" == 0' 100
check "VACUUM self-heals wrong-shape trigger: transitions connection state to ok" wait_for 'test "$(conn_stamp)" == "ok"' 100

rec_before=$(conn_records)
sql n \
	"INSERT INTO pairs VALUES (504, 4)" \
	"UPDATE pairs SET parent_id = parent_id + 1 WHERE member_id = 70" \
	"DELETE FROM pairs WHERE member_id = 80" >/dev/null || bail "DML after wrong-shape self-heal failed"
rec_after=$(conn_records)
check "DML after wrong-shape self-heal appends records to the pair journal" test "$rec_after" -gt "$rec_before"

finish
