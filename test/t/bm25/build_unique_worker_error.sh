#!/usr/bin/env bash
# A worker of a parallel build of a unique bm25 index finds a duplicate while the leader deletes the keys it has read. The build fails with the error of the
# worker, whatever call of the leader receives it. The gates of the test give the order: the leader reads a partition, a worker fails and exits, the leader goes on.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 2
gate=7930
node_init uw 1 "autovacuum = off
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_maintenance_workers = 2
maintenance_work_mem = 2MB"
node_start uw || bail "start failed"
sql uw "CREATE EXTENSION pg_sift" "CREATE TABLE docs (body text) WITH (parallel_workers = 2)" \
	"INSERT INTO docs SELECT 'token' || i / 2 FROM generate_series(0, 31999) i" >/dev/null || bail "setup failed"
take=$((gate + $(phase SIFT_TEST_PHASE_BM25_UNIQUE_TAKE))) read=$((gate + $(phase SIFT_TEST_PHASE_BM25_UNIQUE_READ)))
waits() { [[ $(sql uw "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND objid = $1") -ge 1 ]]; }
no_workers() { [[ $(sql uw "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'parallel worker'") == 0 ]]; }
sess_open uw guards
sess_say guards "SELECT pg_advisory_lock($take), pg_advisory_lock($read); \echo locked"
wait_for "grep -q ^locked $(dir uw)/guards.out" 10 || bail "the gates are not closed"
sess_open uw build
sess_say build "\set VERBOSITY verbose
SET sift.test_phase_gate = $gate; CREATE UNIQUE INDEX docs_unique ON docs USING sift (body); \echo state :SQLSTATE"
wait_for "waits $read && waits $take" 20 || bail "the leader and a worker did not reach the gates"
sess_say guards "SELECT pg_advisory_unlock($take);"
wait_for no_workers 20 || bail "the workers did not exit"
sess_say guards "SELECT pg_advisory_unlock($read);"
wait_for "grep -q ^state $(dir uw)/build.out" 20 || bail "the build did not end"
diag "$(cat "$(dir uw)/build.out")"
check "the build fails with SQLSTATE 23505" grep -qx "state 23505" "$(dir uw)/build.out"
check "the error is that of the worker" grep -q "parallel worker" "$(dir uw)/build.out"
sess_close build
sess_close guards
