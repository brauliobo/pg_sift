#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

pg_config --configure | grep -q -- --enable-injection-points || { echo "1..0 # SKIP PostgreSQL without injection points"; exit 0; }
((PG_MAJOR >= 18)) || { echo "1..0 # SKIP named injection waits require PostgreSQL 18"; exit 0; }

batch=sift-fsm-release-unpublished-batch
retry=sift-test-fsm-release-retry
plan 5
node_init ret 1 "autovacuum = off
sift.async_maintenance = off
sift.shared_cache_kb = 0
sift.test_dsm_fail = 'sift_shm_lease'"
node_start ret || bail "start failed"
sql ret <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE EXTENSION injection_points;
CREATE FUNCTION retry_unpublished(regclass, bigint, bigint) RETURNS void
AS '$libdir/pg_sift', 'sift_test_f2_release_retry' LANGUAGE C STRICT;
CREATE TABLE events (id integer PRIMARY KEY, quantity integer);
INSERT INTO events VALUES (1, 10);
CREATE INDEX events_idx ON events USING sift_col (id, quantity) WITH (track_changes = 'id');
VACUUM (FREEZE) events;
CREATE TABLE holes AS
SELECT n, (sift._test_f2_alloc('events_idx', n)).start AS blk
FROM (VALUES (16), (1), (8), (1), (4), (1)) AS sizes(n);
SELECT sift._test_f2_release('events_idx', blk, n, 'none') FROM holes WHERE n > 1;
SELECT sift._test_f2_reclaim('events_idx');
SQL
run=$(sql ret "SELECT (sift._test_f2_alloc('events_idx', 31)).start") || bail "allocate data extent"
page=$(sql ret "SELECT sift._test_f2_meta_alloc('events_idx')") || bail "allocate metadata page"
sql ret "SELECT injection_points_attach('$batch', 'error'), injection_points_attach('$retry', 'wait')" >/dev/null || bail "attach injection points"

sql ret "SELECT retry_unpublished('events_idx', $run, $page)" >"$(dir ret)/release.log" 2>&1 &
writer=$!
waiting() { sql ret "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'InjectionPoint' AND wait_event = '$retry'"; }
wait_for '[[ $(waiting) == 1 ]]' 30 || bail "release did not reach retry: $(cat "$(dir ret)/release.log")"
check "the release stopped after a committed WAL batch" test "$(waiting)" = 1
sql ret "SELECT injection_points_detach('$batch')" >/dev/null || bail "detach error injection"
sql ret "DELETE FROM events WHERE id = 1" >/dev/null || bail "publish a pending delete"
published() { sql ret "SELECT count(*) FROM sift.col_extents('events_idx') WHERE what = 'pend_del' AND first_block = $page"; }
diag "returned block $page, published pending block $(sql ret "SELECT first_block FROM sift.col_extents('events_idx') WHERE what = 'pend_del'")"
check "another writer publishes the returned metadata page" test "$(published)" = 1
sql ret "SELECT injection_points_wakeup('$retry')" >/dev/null || bail "release retry"
check "the remaining owned pages return successfully" wait "$writer"
check "the published page still belongs to the pending chain" test "$(published)" = 1

sql ret "SELECT sift._test_f2_release('events_idx', blk, 1, 'none') FROM holes WHERE n = 1" >/dev/null || bail "return the separator blocks"
out=$(sql ret "SELECT * FROM sift.check('events_idx', true)") || bail "verify the published index"
check "the published index passes sift.check" test -z "$out"
finish
