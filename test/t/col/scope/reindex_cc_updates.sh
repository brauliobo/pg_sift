#!/usr/bin/env bash
# REINDEX CONCURRENTLY of a scope index: an UPDATE that leaves every column of the index alone, made while the copy is ready and before its validation, reaches the copy as a column delta
# record that moves the row to the new heap address. The validation must find the row there, not insert it a second time: the copy's scope summary would return it twice. The order is
# explicit: the build waits at its gate, a writer's lock holds the copy between ready and validation while the update commits, then the validation runs, in parallel workers.
# A fold of the copy's chains while the validation waits between its read of the rows written at an address and its read of the rows moved there (gate SIFT_F2_GATE_VALIDATE_MOVED, 44)
# writes the moved rows at their addresses: the second read finds them there.
# The worker stays off until the last case, which folds under load. The index is of Format 2.0 on both runs: a Format 1 index has no scope read of its own.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }
G=7950
plan 11
node_init ru 59 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off
sift.maintenance_naptime = 200
sift.max_maint_workers = 1"
node_start ru || bail "start failed"
D=$(dir ru)
sql ru <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE pairs (m int, t int, PRIMARY KEY (m, t));
INSERT INTO pairs VALUES (1, 1);
CREATE INDEX pair_log ON pairs USING sift_col (m, t) WITH (track_changes = 'ctid');
CREATE TABLE facts (id int PRIMARY KEY, m int, ts timestamp NOT NULL, pad text) WITH (parallel_workers = 2);
CREATE INDEX facts_pad ON facts (pad);
INSERT INTO facts SELECT i, 1, timestamp '2026-01-01' + i * interval '1 day', 'old' FROM generate_series(1, 12) i;
VACUUM (FREEZE, ANALYZE) facts, pairs;
CREATE INDEX facts_col ON facts USING sift_col (id, m, ts) WITH (scope = 't: m -> pairs(m, t) max_multiplicity(8)', key_order = 'm, ts');
SQL

TOP="SELECT id, ts FROM facts WHERE m IN (SELECT m FROM pairs WHERE t = 1) ORDER BY ts DESC, id DESC LIMIT 3"
COUNT="SELECT count(*) FROM facts f JOIN pairs p ON p.m = f.m WHERE p.t = 1"
same() { [[ $(sql ru "SET sift.agg_force = on" "$1") == "$(sql ru "SET sift.enable_agg = off" "SET sift.enable_col_scan = off" "$1")" ]] || { diag "$(sql ru "SET sift.agg_force = on" "$1")"; return 1; }; }
build_waits() { [[ $(sql ru "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND classid = 20983 AND objid = 8 AND NOT granted") == 1 ]]; }
validation_waits() { [[ $(sql ru "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND objid = $((G + $(phase SIFT_F2_GATE_VALIDATE_MOVED))) AND objsubid = 1 AND NOT granted") -ge 1 ]]; }
ready() { [[ $(sql ru "SELECT indisready AND NOT indisvalid FROM pg_index WHERE indexrelid = 'facts_col_ccnew'::regclass") == t ]]; }
inserted() { sed -n 's/.*sift concurrent validation: .*, \([0-9]*\) missing inserted/\1/p' "$D/build.out"; }
not_failed() { ! grep -q ERROR "$D/build.out"; }
delta_pages() { sql ru "SELECT coalesce(sum(nblocks), 0) FROM sift.col_extents('$1') WHERE what = 'col_delta'"; }

# reindex GATE UPDATE [AFTER_UPDATE]: REINDEX CONCURRENTLY facts_col, the build held at its gate and, with GATE, its validation at gate 44; UPDATE commits once the copy (oid $copy) is ready, before
# the validation. AFTER_UPDATE runs while the writer still holds back validation.
reindex() {
	sess_open ru gate
	sess_say gate "SELECT pg_advisory_lock(20983, 8); SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_VALIDATE_MOVED)))) WHERE $1; SELECT 'locked';"
	wait_for "grep -qx locked '$D/gate.out'" 20 || bail "gate lock"
	sess_open ru build
	sess_say build "\\set ON_ERROR_STOP on"
	sess_say build "LOAD 'pg_sift'; SET sift.test_build_gate = on; SET sift.test_phase_gate = $G; SET max_parallel_maintenance_workers = 2; SET client_min_messages = DEBUG1; REINDEX INDEX CONCURRENTLY facts_col;"
	wait_for build_waits 20 || bail "the build did not reach its gate: $(tail -20 "$D/build.out")"
	sess_open ru writer
	sess_say writer "BEGIN; LOCK TABLE facts IN ROW EXCLUSIVE MODE; SELECT 'locked';"
	wait_for "grep -qx locked '$D/writer.out'" 20 || bail "writer lock"
	sess_say gate "SELECT pg_advisory_unlock(20983, 8);"
	wait_for ready 20 || bail "the copy did not get ready: $(tail -20 "$D/build.out")"
	copy=$(sql ru "SELECT 'facts_col_ccnew'::regclass::oid")
	sql ru "$2" >/dev/null || bail "update failed"
	"${3:-true}"
	sess_close writer
}

reindex false "UPDATE facts SET pad = 'new' WHERE id = 12"
sess_close gate
sess_close build
check "the REINDEX succeeds" not_failed
check "the validation inserts no row the copy holds at its new address ($(inserted))" test "$(inserted)" == 0
check "the newest rows of the scope are each row once" same "$TOP"
check "the scope count is the join's" same "$COUNT"

sql ru "INSERT INTO facts SELECT i, 1, timestamp '2026-01-01' + i * interval '1 minute', 'old' FROM generate_series(13, 10000) i" "VACUUM (FREEZE, ANALYZE) facts" >/dev/null ||
	bail "growing the table failed"
reindex true "UPDATE facts SET pad = 'b'"
wait_for validation_waits 30 || bail "the validation did not reach its gate: $(tail -20 "$D/build.out")"
fold() {
	sql ru "SELECT bool_and(done) FROM sift._test_f2_partitions($copy) p,
		sift._test_f2_compact($copy, p.part_id, NULL, ARRAY(SELECT part_gen FROM sift.parts($copy) q WHERE q.part_id = p.part_id))" >/dev/null &&
		[[ $(delta_pages "$copy") == 0 ]]
}
check "the copy's chains fold while the validation waits between its reads" wait_for fold 30
sess_say gate "SELECT pg_advisory_unlock($((G + $(phase SIFT_F2_GATE_VALIDATE_MOVED))));"
sess_close gate
sess_close build
check "the REINDEX succeeds" not_failed
check "the validation inserts no row the copy's chains moved ($(inserted))" test "$(inserted)" == 0
check "the newest rows of the scope are each row once" same "$TOP"
check "the scope count is the join's" same "$COUNT"

# Under load: the worker is asked to fold the copy while the validation runs, without a gate between its reads (off until now, so that no fold came before the gates)
sql ru "ALTER SYSTEM SET sift.async_maintenance = on" "SELECT pg_reload_conf()" >/dev/null || bail "turning the worker on failed"
enqueue_fold() {
	sql ru "SELECT sift._test_f2_maint_enqueue_part($copy, k, part_id, key_lo) FROM sift._test_f2_partitions($copy), unnest('{3,11}'::int[]) k" >/dev/null ||
		bail "enqueue failed"
}
reindex false "UPDATE facts SET pad = 'c'" enqueue_fold
sess_close gate
sess_close build
check "the REINDEX succeeds, and the validation inserts no row the copy's chains moved ($(inserted))" test "$(inserted)" == 0
check "the scope count is the join's" same "$COUNT"
finish
