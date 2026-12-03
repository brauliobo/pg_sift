#!/usr/bin/env bash
# A maintenance worker recovers from an ERROR as a PostgreSQL background worker does and lives on: a step that fails with Block 0 locked and the manifest registry held (the commit of a
# compaction, sift.test_dsm_fail names manifest_held for the workers only), and a rescan of the database that fails with pg_class open in its transaction (maint_rescan). Each error is reported, the server
# stays up (restart_after_crash = off: a worker that died of an assertion or a PANIC stops it), no lock is reported leaked, and once the failures stop the workers complete their steps again.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 6
node_init mr 7 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.async_maintenance = on
sift.test_col_net = off
sift.maintenance_naptime = '1s'"
node_start mr || bail "start failed"
real_node mr "ALTER SYSTEM"
sql mr "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "setup failed"
[[ $(sql mr "SELECT count(*) FROM pg_settings WHERE name = 'sift.test_dsm_fail'") == 1 ]] || bail "the release library has no failure points"
# an index of three parts, and a request of the workers to compact them (the session sets no failure point)
completed() { sql mr "SELECT completed FROM sift._test_maint_stats()"; }
load() {
	sql mr "SET sift.test_dsm_fail = ''" "CREATE TABLE $1 (id int, k int) WITH (autovacuum_enabled = false)" "CREATE INDEX $1_col ON $1 USING sift_col (id, k)" \
		"INSERT INTO $1 SELECT g, g % 10 FROM generate_series(1, 3000) g" "SELECT sift.col_promote('$1_col')" \
		"INSERT INTO $1 SELECT g, g % 10 FROM generate_series(3001, 6000) g" "SELECT sift.col_promote('$1_col')" \
		"INSERT INTO $1 SELECT g, g % 10 FROM generate_series(6001, 9000) g" "SELECT sift.col_promote('$1_col')" \
		"SELECT sift._test_maint_rescan()" "SELECT sift._test_maint_enqueue('$1_col', 3)" >/dev/null || bail "the load of $1 failed"
}
logged() { [[ $(node_log mr | grep -c "$1") -ge 1 ]]; }
reload() { sql mr "ALTER SYSTEM $1" "SELECT pg_reload_conf()" >/dev/null; }

reload "SET sift.test_dsm_fail = 'manifest_held,maint_rescan'"
load w1
check "a step that fails with Block 0 locked is reported" wait_for "logged '(manifest_held)'" 60
check "a rescan that fails in its transaction is reported" wait_for "logged '(maint_rescan)'" 60
check "the server stays up" test "$(sql mr "SELECT 1")" == 1
reload "RESET sift.test_dsm_fail"
c0=$(completed)
load w2
check "the workers complete steps once the failures stop" wait_for "[[ \$(completed) -gt $c0 ]]" 60
check "the index of the failed compaction is consistent" test "$(sql mr "SELECT count(*) FROM sift.check('w1_col', true)")" == 0
out=$(node_log mr | grep -E "leaked|you don't own|TRAP|PANIC|terminated by signal" || true)
check "no lock, pin or process was lost" test -z "$out"
finish
