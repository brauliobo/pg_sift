#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing'; exit 0; fi

plan 16
node_init quiet 1 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.max_derived_workers = 1
sift.derived_refresh_delay = '30min'
sift.maintenance_naptime = 200
max_parallel_maintenance_workers = 0
log_min_messages = debug1"
node_start quiet || bail "start"
sql quiet <<'SQL' >/dev/null || bail "fixture"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
CREATE TABLE samples(id int PRIMARY KEY, grp int, val int);
INSERT INTO samples SELECT i, i%8, i%17 FROM generate_series(1,2048) i;
VACUUM (FREEZE, ANALYZE) samples;
CREATE INDEX source_idx ON samples USING sift_col(id, grp, val) WITH(key_order='id', preagg='off');
SELECT format('CREATE INDEX roll%s ON samples USING sift_preagg(grp) INCLUDE(val)
 WITH(granularity=''granule'', refresh=''async'')', i) FROM generate_series(1,6) i \gexec
CREATE TABLE original AS SELECT manifest_version FROM sift._test_f2_meta('source_idx');
CREATE FUNCTION step(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
 LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';
SQL
base_idle() {
	[[ $(sql quiet "SELECT NOT EXISTS (SELECT FROM sift_internal.maint_queue() WHERE relation='source_idx'::regclass)") == t ]]
}
wait_for base_idle 20 || bail "initial queue"
before=$(sql quiet "SELECT enqueued FROM sift._test_maint_stats()")
sql quiet "SELECT sift._test_maint_enqueue('source_idx',8)" >/dev/null || bail "tail request"
wait_for base_idle 20 || bail "tail completion"
read -r extra queued silent <<<"$(sql quiet "SELECT concat_ws(' ', enqueued-$before-1, pending,
 (SELECT count(*) FROM sift_internal.maint_queue() WHERE queued AND last_skip IS NULL))
 FROM sift._test_maint_stats()")"
diag "new requests=$extra pending=$queued silent=$silent"
check "tail leaves source identity unchanged" test "$(sql quiet "SELECT m.manifest_version=o.manifest_version
 FROM sift._test_f2_meta('source_idx') m CROSS JOIN original o")" = t
check "unchanged tail produces no refresh requests" test "$extra" -eq 0
check "no delayed follow-up queue" test "$queued" -eq 0
check "queued work explains its wait" test "$silent" -eq 0
before=$(sql quiet "SELECT enqueued FROM sift._test_maint_stats()")
sql quiet "SELECT sift._test_maint_enqueue('source_idx',7)" >/dev/null || bail "merge request"
wait_for base_idle 20 || bail "merge completion"
extra=$(sql quiet "SELECT enqueued-$before-1 FROM sift._test_maint_stats()")
diag "merge without neighbours: new requests=$extra"
check "a merge that joins nothing produces no refresh requests" test "$extra" -eq 0
control=$(sql quiet "SELECT count(*), sum(wal), count(*) FILTER (WHERE busy OR more)
 FROM generate_series(1,6) i CROSS JOIN LATERAL step(('roll'||i)::regclass,10,0)")
diag "clean step count|WAL|additional work=$control"
check "all six controls finish without writes or another step" test "$control" = '6|0|0'
out=$(sql quiet "SET sift.async_maintenance=off" "EXPLAIN (ANALYZE, BUFFERS, WAL, TIMING OFF, COSTS OFF)
 SELECT * FROM generate_series(1,100) i CROSS JOIN LATERAL step(('roll'||(1+i%6))::regclass,10,0)")
diag "$out"
check "all rollups check clean" test "$(sql quiet "SELECT count(*) FROM generate_series(1,6) i
 CROSS JOIN LATERAL sift.check(('roll'||i)::regclass,true)")" = 0
check "no background derived claims before debounce expires" test "$(node_log quiet | grep -c 'sift derived claim=')" -eq 0
sql quiet <<'SQL' >/dev/null || bail "savepoint fixture"
SET sift.async_maintenance=off;
CREATE TABLE scratch(id int PRIMARY KEY, grp int, val int);
INSERT INTO scratch SELECT i,i%8,i%17 FROM generate_series(1,2048) i;
VACUUM (FREEZE,ANALYZE) scratch;
CREATE INDEX scratch_base ON scratch USING sift_col(id,grp,val)
 WITH(key_order='id',preagg='off',track_changes='ctid');
CREATE INDEX scratch_roll ON scratch USING sift_preagg(grp) INCLUDE(val) WITH(granularity='granule',refresh='async');
SET sift.async_maintenance=on;
SELECT * FROM sift._test_maint_rel_stats('scratch_roll',true);
BEGIN;
SAVEPOINT a;
INSERT INTO scratch SELECT i,i%8,i%17 FROM generate_series(2049,4096) i;
SELECT sift._test_f2_stage_flush('scratch_base');
ROLLBACK TO a;
COMMIT;
SQL
requests=$(sql quiet "SELECT enqueued FROM sift._test_maint_rel_stats('scratch_roll')")
diag "rolled-back refresh requests=$requests"
check "savepoint undoes logical insert" test "$(sql quiet 'SELECT count(*) FROM scratch')" = 2048
check "rolled-back rows contribute no derived demand" test "$requests" -eq 0
# demand SQL...: the refresh requests a transaction leaves for a derived index made for it alone (the watch counts new queue entries)
demand() {
	sql quiet "SET sift.async_maintenance=off" "DROP INDEX IF EXISTS case_roll" \
		"CREATE INDEX case_roll ON scratch USING sift_preagg(grp) INCLUDE(val) WITH(granularity='granule',refresh='async')" \
		"SELECT FROM sift._test_maint_rel_stats('case_roll',true)" >/dev/null || bail "case index"
	sql quiet "SET sift.async_maintenance=on" "$@" >/dev/null || bail "$1"
	sql quiet "SELECT enqueued FROM sift._test_maint_rel_stats('case_roll',false)"
}
add() { echo "INSERT INTO scratch SELECT i,i%8,i%17 FROM generate_series($1,$2) i;"; }
flush="SELECT sift._test_f2_stage_flush('scratch_base');"
rows=$(demand "BEGIN; SAVEPOINT a; $(add 4097 4196) SAVEPOINT b; $(add 4197 6244) $flush ROLLBACK TO b; RELEASE a; COMMIT;")
diag "outer commit after nested rollback: requests=$rows"
check "rows kept past a nested rollback still ask for a refresh" test "$rows" -eq 1
mixed=$(demand "BEGIN; $(add 6245 6344) SAVEPOINT a; $(add 6345 8392) $flush ROLLBACK TO a; COMMIT;")
diag "one flush of committed and rolled-back rows: requests=$mixed"
check "committed rows flushed with rolled-back ones keep their demand" test "$mixed" -eq 1
child=$(demand "BEGIN; SAVEPOINT a; $(add 8393 8492) SAVEPOINT b; $(add 8493 10540) RELEASE b; $flush ROLLBACK TO a; COMMIT;")
diag "released child of a rolled-back savepoint: requests=$child"
check "rows of a released child go with their rolled-back parent" test "$child" -eq 0
check "only committed rows remain" test "$(sql quiet 'SELECT count(*) FROM scratch')" = 2248
changed=$(demand "BEGIN; $(add 12589 12688)
 CREATE INDEX scratch_roll2 ON scratch USING sift_preagg(grp) INCLUDE(val) WITH(granularity='granule',refresh='async'); COMMIT;")
diag "index created after the change in one transaction: requests=$changed"
check "an index change in the transaction keeps the demand of its rows" test "$changed" -eq 1
check "all derived indexes check clean" test "$(sql quiet "SELECT count(*) FROM sift.check('scratch_roll',true)
 UNION ALL SELECT count(*) FROM sift.check('scratch_roll2',true) UNION ALL SELECT count(*) FROM sift.check('case_roll',true)" | sort -u)" = 0
finish
