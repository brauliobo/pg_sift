#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 3
node_init ct 106 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off
sift.max_maint_workers = 1
sift.maintenance_naptime = 200
lock_timeout = '100ms' # timeout-ok: bounds the worker's lock wait in InitPostgres
log_error_verbosity = verbose"
node_start ct || bail "start failed"
D=$(dir ct)
live() {
	psql -X -At -q -v ON_ERROR_STOP=1 -h "$D/sock" -p "$(port ct)" -U postgres -d live "${@/#/--command=}"
}
sql ct "CREATE DATABASE live" "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"
live "CREATE EXTENSION pg_sift_test CASCADE" "CREATE TABLE events (id int) USING sift_table" "INSERT INTO events SELECT generate_series(1, 1000)" >/dev/null ||
	bail "setup of live failed"

sess_open ct hold
sess_say hold "SELECT sift._test_maint_workers_hold(1);"
wait_for "grep -qx 1 '$D/hold.out'" 30 || bail "the worker slot was not held"
out=$(live "SET sift.async_maintenance = on" "SELECT sift._test_maint_enqueue('events'::regclass, 3)")
[[ $out == queued ]] || bail "the request was not queued: $out"

sess_open ct rename
sess_say rename "BEGIN;"
sess_say rename "ALTER DATABASE live RENAME TO renamed;"
sess_say rename "SELECT datname FROM pg_database WHERE datname = 'renamed';"
wait_for "grep -qx renamed '$D/rename.out'" 30 || bail "rename did not finish"

sess_say hold "SELECT sift._test_maint_workers_hold(0);"
sess_close hold
workers_failed() {
	(( $(grep -c '55P03: canceling statement due to lock timeout' "$D/postgres.log") >= 3 &&
		$(grep -c 'background worker "sift maintenance" .* exited with exit code 1' "$D/postgres.log") >= 3 ))
}
check "three workers timed out waiting for the live database lock" wait_for workers_failed 30
out=$(sql ct "SELECT pending FROM sift._test_maint_stats()")
check "the original request stays queued after three connection failures" test "$out" = 1

sess_say rename "ROLLBACK;"
sess_close rename
drained() {
	out=$(sql ct "SELECT pending, completed FROM sift._test_maint_stats()") && [[ $out == 0\|* ]]
}
wait_for drained 30 || bail "maintenance did not drain"
check "the original request completes after the lock is released" test "$out" = '0|1'
finish
