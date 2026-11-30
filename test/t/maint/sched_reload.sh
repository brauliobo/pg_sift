#!/usr/bin/env bash
# The launcher of the background maintenance takes a reload (pg_reload_conf) of sift.max_maint_workers without a restart: a server started with the workers off (0) starts them
# once the setting is raised and reloaded, and its queue drains.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 4
node_init sr 2 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 0
sift.maintenance_naptime = 30000"
node_start sr || bail "start failed"
sql sr "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" "CREATE TABLE t (id int) USING sift_table" \
	"INSERT INTO t SELECT g FROM generate_series(1, 1000) g" >/dev/null || bail "setup failed"
stat() { sql sr "SELECT $1 FROM sift._test_maint_stats()"; }

check "with the workers off a request is refused" test "$(sql sr "SELECT sift._test_maint_enqueue('t'::regclass::oid, 3)")" == unavailable
sql sr "ALTER SYSTEM SET sift.max_maint_workers = 1" >/dev/null
pg_ctl -D "$(dir sr)/data" reload >/dev/null
check "a session sees the reloaded setting" wait_for "[[ \$(sql sr 'SHOW sift.max_maint_workers') == 1 ]]" 10
sql sr "SELECT sift._test_maint_workers_hold(1)" \
	"SELECT sift._test_maint_enqueue((4000000000 - i)::oid::regclass, 1) FROM generate_series(1, 64) i" \
	"SELECT sift._test_maint_workers_hold(0)" >/dev/null || bail "could not seed the backlog"
check "a new request wakes the launcher" test "$(sql sr "SELECT sift._test_maint_enqueue('t'::regclass::oid, 3)")" == queued
check "one worker drains more than 16 requests within one 30-second nap" wait_for "[[ \$(stat spawned) -ge 1 && \$(stat completed) == 65 && \$(stat pending) == 0 ]]" 10
finish
