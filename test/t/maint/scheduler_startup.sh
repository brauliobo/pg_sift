#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 9
node_init startup 1 "shared_preload_libraries = ''
sift.maintenance_naptime = 200
sift.test_create_format1 = off
sift.max_maint_workers = 1"
node_start startup || bail "start failed"
sql startup "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"

# the session that creates the queue also asks for a scan of the database: without a queue there is none
check "dropping an ordinary table creates no queue" test "$(sql startup "SET sift.async_maintenance = on" \
	"CREATE TABLE plain (id int PRIMARY KEY)" "DROP TABLE plain" \
	"SELECT count(*) FROM sift.shared_memory() WHERE name = 'sift_maint'")" = 0
check "the same backend reattaches the scheduler after a transient DSM miss" test "$(sql startup \
	"LOAD 'pg_sift'" "SET sift.test_dsm_fail = 'sift_maint'" "SET sift.async_maintenance = on" \
	"SELECT sift._test_maint_enqueue(4000000000::oid::regclass, 1)" "RESET sift.test_dsm_fail" \
	"SET sift.async_maintenance = off" "SET sift.async_maintenance = on" "SELECT sift._test_maint_enqueue(4000000000::oid::regclass, 1)")" = $'unavailable\nqueued'
worked() { [[ $(sql startup "SELECT completed = 1 AND pending = 0 FROM sift._test_maint_stats()") == t ]]; }
check "the recovered queue runs the request" wait_for worked 30

sql startup "CREATE TABLE events (id int)" "CREATE INDEX events_idx ON events USING sift_col (id)" \
	"SET sift.async_maintenance = on" \
	"CREATE FUNCTION pg_temp.delay(regclass) RETURNS void AS 'pg_sift', 'sift_test_maint_delay' LANGUAGE C STRICT" \
	"SELECT pg_temp.delay('events_idx')" >/dev/null || bail "cannot delay the request"
check "the delayed request stays queued across the idle horizon" test "$(sql startup \
	"SELECT pending = 1 FROM sift._test_maint_stats()")" = t
retried() { [[ $(sql startup "SELECT completed = 2 AND pending = 0 FROM sift._test_maint_stats()") == t ]]; }
check "a dynamic worker drains the delayed request without another enqueue" wait_for retried 30

# Start a fresh queue under a different code identity, while PostgreSQL loads the normal binary for each worker.
# A queue that no session uses is freed when a process of another build attaches a table, so one session stays.
log="$(dir startup)/postgres.log"
sess_open startup alternate
sess_say alternate "SET sift.async_maintenance = on;
CREATE FUNCTION pg_temp.build(text) RETURNS void AS 'pg_sift', 'sift_test_maint_build' LANGUAGE C STRICT;
SELECT pg_temp.build('alternate'); SELECT sift._test_maint_enqueue('events_idx', 1);"
sess_wait alternate '^queued$' || bail "cannot start the mismatched worker"
check "the mismatched code identity is reported" wait_for 'grep -q "differs from scheduler build alternate" "$log"' 30
sql startup "SELECT sift._test_dsm_attach('probe', 1024)" >/dev/null || bail "cannot attach a table with the normal build"
check "a later enqueue clears the rejected reservation and reports the queue unavailable" test "$(sql startup \
	"SET sift.async_maintenance = on" \
	"CREATE FUNCTION pg_temp.build(text) RETURNS void AS 'pg_sift', 'sift_test_maint_build' LANGUAGE C STRICT" \
	"SELECT pg_temp.build('alternate')" "SELECT sift._test_maint_enqueue('events_idx', 1)" \
	"SELECT spawned, pending FROM sift._test_maint_stats()" "SELECT queue FROM sift._test_maint_workers()" | tail -3)" = $'unavailable\n1|1\n0'
check "only one mismatched worker was logged" test "$(grep -c 'differs from scheduler build alternate' "$log")" = 1
sess_close alternate

node_init exhausted 2 "shared_preload_libraries = ''"
node_start exhausted || bail "exhaustion node failed to start"
check "the DSM directory and memory reporting work after main shared memory is exhausted" test "$(sql exhausted \
	"CREATE FUNCTION pg_temp.exhaust() RETURNS bigint AS 'pg_sift', 'sift_test_exhaust_main_shmem' LANGUAGE C" \
	"SELECT pg_temp.exhaust() > 0" "CREATE EXTENSION pg_sift_test CASCADE" \
	"SELECT sift._test_dsm_attach('probe', 1024)" \
	"SELECT EXISTS (SELECT FROM sift.shared_memory())")" = $'t\nt\nt'
finish
