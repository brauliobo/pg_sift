#!/usr/bin/env bash
# A background maintenance worker that crashes the server (SIGABRT) during a step on one index must not cause a tight crash loop after PostgreSQL's crash restart: the crash marker and per-(db, rel,
# kind) counter survive the restart, apply backoff through the existing scheduler slot, and after 3 crashes quarantine the index through sift's existing quarantine machinery (sift.quarantine reports
# the reason, queries run exact on the heap, other indexes keep being maintained, and REINDEX clears it).
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 7
node_init cl 7 "autovacuum = off
restart_after_crash = on
shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.async_maintenance = on
sift.test_col_net = off
sift.maintenance_naptime = '1s'"
node_start cl || bail "start failed"
real_node cl "ALTER SYSTEM"
sql cl "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "setup failed"
[[ $(sql cl "SELECT count(*) FROM pg_settings WHERE name = 'sift.test_maint_crash'") == 1 ]] || bail "the release library has no sift.test_maint_crash hook"

sql cl \
	"CREATE TABLE bad (id int, k int) WITH (autovacuum_enabled = false)" \
	"CREATE INDEX bad_col ON bad USING sift_col (id, k)" \
	"INSERT INTO bad SELECT g, g % 10 FROM generate_series(1, 6000) g" \
	"SELECT sift.promote('bad_col')" \
	"CREATE TABLE good (id int, k int) WITH (autovacuum_enabled = false)" \
	"CREATE INDEX good_col ON good USING sift_col (id, k)" \
	"INSERT INTO good SELECT g, g % 10 FROM generate_series(1, 6000) g" \
	"SELECT sift.promote('good_col')" >/dev/null || bail "fixture load failed"

crashes() { node_log cl | grep -c "terminated by signal" || true; }
completed() { sql cl "SELECT completed FROM sift._test_maint_stats()" 2>/dev/null || echo 0; }
quarantined() {
	sql cl "SELECT count(*) FROM sift.quarantine WHERE index = 'bad_col'::regclass AND reason LIKE 'maintenance crashed the server 3 times%'" 2>/dev/null || echo 0
}

# Trigger crashes only on bad_col's maintenance step (K = 3).
SIFT_TMP=$(dir cl) leak_expect 3 'terminated by signal 6'
sql cl "ALTER SYSTEM SET sift.test_maint_crash = 'bad_col'" "SELECT pg_reload_conf()" >/dev/null || bail "reload failed"
sql cl "INSERT INTO bad SELECT g, g % 10 FROM generate_series(6001, 9000) g" \
	"SELECT sift._test_maint_rescan()" "SELECT sift._test_maint_enqueue('bad_col', 1)" >/dev/null || bail "bad enqueue failed"

check "first crash restart occurred" wait_for "[[ \$(crashes) -ge 1 ]]" 60
check "bad_col is quarantined after 3 crashes with reason" wait_for "[[ \$(quarantined) -eq 1 ]]" 90
check "crash count stopped at 3 (crashes=$(crashes))" test "$(crashes)" -eq 3

# Queries on bad return exact answers via the heap while bad_col is quarantined.
bad_cnt=$(sql cl "SELECT count(*) FROM bad")
check "queries on bad return exact answers via heap" test "$bad_cnt" -eq 9000

# Other indexes keep being maintained while bad_col is quarantined.
c0=$(completed)
sql cl "INSERT INTO good SELECT g, g % 10 FROM generate_series(6001, 9000) g" \
	"SELECT sift._test_maint_rescan()" "SELECT sift._test_maint_enqueue('good_col', 1)" >/dev/null || bail "good enqueue failed"
check "other index maintenance still completes" wait_for "[[ \$(completed) -gt $c0 ]]" 60

# Clearing the fault and reindexing clears bad_col from sift.quarantine.
sql cl "ALTER SYSTEM RESET sift.test_maint_crash" "SELECT pg_reload_conf()" >/dev/null || bail "reset failed"
check "REINDEX clears bad_col cleanly" sql cl "REINDEX INDEX bad_col"
check "bad_col is no longer in sift.quarantine after REINDEX" test "$(sql cl "SELECT count(*) FROM sift.quarantine WHERE index = 'bad_col'::regclass")" -eq 0

# Wait for maintenance workers to drain and exit before leakcheck runs.
idle() {
	test "$(sql cl "SELECT pending = 0 AND queue = 0 FROM sift._test_maint_stats(), sift._test_maint_workers()")" = t
}
wait_for idle 60 || true
finish
