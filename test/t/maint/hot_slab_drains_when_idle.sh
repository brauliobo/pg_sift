#!/usr/bin/env bash
# A hot directory below the size that asks for a flush drains once its partition goes idle: the one a writer promotes, and the
# replacement a flush leaves holding the rows written while it published.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing'; exit 0; fi

plan 7
node_init hot 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.max_maint_workers = 1
sift.maintenance_naptime = 200
sift.test_limits = 'f2_granule_rows=64'"
node_start hot || bail "start"
sql hot <<'SQL' >/dev/null || bail "fixture"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE events (id int PRIMARY KEY, quantity int);
INSERT INTO events SELECT -g, g FROM generate_series(1,256) g;
CREATE INDEX events_idx ON events USING sift_col (id, quantity) WITH (track_changes='id');
SQL
promoted=$(sql hot <<'SQL'
BEGIN;
SELECT sift._test_f2_l0_hot_promote('events_idx', true);
INSERT INTO events SELECT g, g FROM generate_series(1,64) g;
COMMIT;
SQL
) || bail "promote and write"
check "the write lands in a hot directory" test "$promoted" = t
drained() { [[ $(sql hot "SELECT l0_slabs FROM sift.status('events_idx')") == 0 ]]; }
wait_for drained 30 || diag "queue: $(sql hot "SELECT job,count(*) FROM sift_internal.maint_queue() GROUP BY job")"
check "the idle hot directory drains" test "$(sql hot "SELECT l0_slabs FROM sift.status('events_idx')")" = 0
check "its rows are in the index" test "$(sql hot "SET sift.agg_force = on" "SELECT count(*), sum(quantity) FROM events")" = "320|34976"
check "the index checks clean" test "$(sql hot "SELECT count(*) FROM sift.check('events_idx', true)")" = 0

gate=$((8500 + $(phase SIFT_F2_GATE_HOT_FLUSH)))
gate_waits() { [[ $(sql hot "SELECT count(*) FROM pg_locks WHERE NOT granted AND locktype = 'advisory' AND objid = $gate") -ge 1 ]]; }
promoted=$(sql hot <<'SQL'
SET sift.async_maintenance = off;
BEGIN;
SELECT sift._test_f2_l0_hot_promote('events_idx', true);
INSERT INTO events SELECT g, g FROM generate_series(101,164) g;
COMMIT;
SQL
) || bail "second promote"
check "a second write lands in a hot directory" test "$promoted" = t
tap_tx_hold hot flush_gate "SELECT pg_advisory_lock($gate)"
sql hot "SET sift.test_phase_gate = 8500" "SELECT sift._test_f2_slab_flush('events_idx', 1, NULL)" >/dev/null &
flush=$!
wait_for gate_waits 60 || bail "the flush did not reach its gate"
sql hot "SET sift.test_dsm_fail = 'l0_shard_0'" "INSERT INTO events SELECT g, g FROM generate_series(201,264) g" >/dev/null || bail "write during the flush"
tap_tx_release flush_gate
wait "$flush" || bail "flush"
diag "slabs after the flush: $(sql hot "SELECT l0_slabs FROM sift.status('events_idx')")"
wait_for drained 30 || diag "queue: $(sql hot "SELECT job,count(*) FROM sift_internal.maint_queue() GROUP BY job")"
check "the replacement drains once the partition goes idle" test "$(sql hot "SELECT l0_slabs FROM sift.status('events_idx')")" = 0
check "every row is in the index" test "$(sql hot "SET sift.agg_force = on" "SELECT count(*), sum(quantity) FROM events")" = "448|58336"
finish
