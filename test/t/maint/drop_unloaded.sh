#!/usr/bin/env bash
# DROP DATABASE from a session that never loaded sift skips its purge of the queued maintenance of the database. The worker started next for those requests finds the database gone,
# and its requests leave the queue then: they do not wait in a connect backoff that, without a launcher, only a later request retries. Its shared manifest slots are released too.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

out=
plan 4
node_init du 105 "autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
sift.shared_cache_kb = 16384
log_min_messages = warning"
node_start du || bail "start failed"
SOCK=$(dir du)/sock
PORT=$(port du)
dbsql() { local db=$1; shift; PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 -h "$SOCK" -p "$PORT" -U postgres -d "$db" "${@/#/--command=}"; }
setup() {
	local db=$1
	sql du "CREATE DATABASE $db" "ALTER DATABASE $db SET sift.async_maintenance = on" >/dev/null || bail "create $db failed"
	dbsql "$db" "CREATE EXTENSION pg_sift_test CASCADE" "CREATE TABLE t (id int) USING sift_table" "INSERT INTO t SELECT g FROM generate_series(1, 1000) g" >/dev/null ||
		bail "setup of $db failed"
}
pending() { dbsql live "SELECT pending FROM sift._test_maint_stats()"; }
manifest_slots() { dbsql live "SELECT sift._test_shm_manifest_stat('slots_valid')"; }
gone_fatals() { grep -c "database $GONE does not exist" "$(dir du)/postgres.log"; }
setup live
base=$(manifest_slots)
setup gone
GONE=$(sql du "SELECT oid FROM pg_database WHERE datname = 'gone'")
[[ $(manifest_slots) -gt $base ]] || bail "the manifest of the dropped database was not registered"
wait_for "[[ \$(pending) == 0 ]]" 30 || bail "the maintenance of the setup did not end"

sess_open du hold
sess_say hold "\\c live"
sess_say hold "SELECT 'held', sift._test_maint_workers_hold(2);"
wait_for "grep -q held '$(dir du)/hold.out'" 10 || bail "the workers were not held"
out=$(dbsql gone "SELECT sift._test_maint_enqueue('t'::regclass::oid, 3)")
[[ $out == queued ]] || bail "the request of gone was not queued: $out"
sql du "DROP DATABASE gone WITH (FORCE)" >/dev/null || bail "the drop of gone failed"
out=$(pending)
check "a drop from a database without sift leaves the request of the dropped database queued" test "$out" = 1

sess_say hold "SELECT sift._test_maint_workers_hold(0);"
sess_close hold
out=$(dbsql live "SELECT sift._test_maint_enqueue('t'::regclass::oid, 3)")
check "the request of the dropped database leaves the queue once a worker finds the database gone" wait_for "[[ \$(pending) == 0 ]]" 10
out=$(gone_fatals)
check "after one failed connection, not a connect backoff" test "$out" = 1
out=
check "the manifest slots of the dropped database are released" wait_for "[[ \$(manifest_slots) == $base ]]" 30
finish
