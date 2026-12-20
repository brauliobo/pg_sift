#!/usr/bin/env bash
# Maintenance lock contention: a relation locked exclusively by a foreground
# session causes the background worker to note a lock yield, return BUSY and
# requeue without failing, then complete promptly once the lock is released.
# Tracked-index heap locking (sift_col_hear_lock_briefly) retries briefly and
# reports lock_not_available instead of waiting behind the foreground lock.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi

plan 7

node_init lcb 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
max_parallel_maintenance_workers = 0
sift.test_phase_gate = 1000
sift.test_limits = 'f2_granule_rows=64'"
node_start lcb || bail "node start failed"

sql lcb <<'SQL' >/dev/null || bail "fixture setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE lcb_t (id int PRIMARY KEY, v int NOT NULL);
INSERT INTO lcb_t SELECT g, g % 17 FROM generate_series(1, 512) g;
CREATE INDEX lcb_col ON lcb_t USING sift_col (id, v)
	WITH (key_order = 'id', track_changes = 'id');
SQL

# Hold ACCESS EXCLUSIVE on lcb_t while a maintenance slab_flush is queued.
tap_tx_hold lcb hold_tbl "BEGIN; LOCK TABLE lcb_t IN ACCESS EXCLUSIVE MODE"
sql lcb "SELECT sift._test_maint_rel_stats('lcb_col', true, 'slab_flush')" >/dev/null
sql lcb "SELECT sift._test_maint_enqueue('lcb_col', 1)" >/dev/null

# Wait until the worker attempts the claim and backs off without completing.
lcb_backed_off() {
	[[ $(sql lcb "SELECT attempts FROM sift._test_maint_rel_stats('lcb_col', false, 'slab_flush')") -ge 1 ]]
}
check "worker attempts slab_flush and backs off while table is locked" wait_for lcb_backed_off 15
check "slab_flush remains queued while table is locked" \
	test "$(sql lcb "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'lcb_col'::regclass AND job = 'slab_flush'")" -ge 1

# With relation_yielded recorded for lcb_col, a P2 step hits the throttled/deferred pacer path (ms < 0 fallback).
sql lcb "SELECT sift._test_maint_step_spent(2, 8, 1048576, 'lcb_col'::regclass::oid)" >/dev/null
# Re-enqueue while backed off (not_before > now, failures = 0) and queue a P2 compact_l1 job.
sql lcb "SELECT sift._test_maint_enqueue('lcb_col', 1)" >/dev/null
sql lcb "SELECT sift._test_maint_enqueue('lcb_col', 3)" >/dev/null

# ALTER INDEX on a tracked index locks its heap briefly without waiting forever.
err=$(sql lcb "ALTER INDEX lcb_col SET (maintenance_cost_delay = 10)" 2>&1) || true
check "ALTER INDEX reports lock_not_available while table is locked" \
	grep -q "could not lock the table of index" <<<"$err"

# Releasing the lock while holding SIFT_TEST_PHASE_MAINT_SLAB_SNAPSHOT pauses the
# claimed slab_flush in flight so a re-enqueue sets s->rerun -> DONE && requeue.
gate_id=$((1000 + $(phase SIFT_TEST_PHASE_MAINT_SLAB_SNAPSHOT)))
tap_tx_hold lcb hold_gate "BEGIN; SELECT pg_advisory_lock($gate_id)"
tap_tx_release hold_tbl
gate_hit() {
	[[ $(sql lcb "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND objid = $gate_id") -ge 1 ]]
}
check "slab_flush pauses at snapshot gate after releasing lock" wait_for gate_hit 15
sql lcb "SELECT sift._test_maint_enqueue('lcb_col', 1)" >/dev/null
tap_tx_release hold_gate
lcb_drained() {
	[[ $(sql lcb "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'lcb_col'::regclass AND job = 'slab_flush'") == 0 ]]
}
check "slab_flush completes promptly after releasing gate" wait_for lcb_drained 15
check "tracked index passes check cleanly after contention" \
	test "$(sql lcb "SELECT count(*) FROM sift.check('lcb_col', true)")" -eq 0

# Hold a P3 tail_shrink claim at SIFT_F2_GATE_TAIL_SHRINK while queueing a P0
# slab_flush so the second worker sees a lower-tier claim (sift_maint_has_lower_claim).
tail_gate_id=$((1000 + $(phase SIFT_F2_GATE_TAIL_SHRINK)))
tap_tx_hold lcb hold_tail "BEGIN; SELECT pg_advisory_lock($tail_gate_id)"
sql lcb "SELECT sift._test_maint_enqueue('lcb_col', 8)" >/dev/null
tail_gate_hit() {
	[[ $(sql lcb "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND objid = $tail_gate_id") -ge 1 ]]
}
check "tail_shrink pauses at gate while holding lower-tier claim" wait_for tail_gate_hit 15
sql lcb "SELECT sift._test_maint_enqueue('lcb_col', 1)" >/dev/null
tap_tx_release hold_tail
wait_for lcb_drained 15 || bail "slab_flush after lower-claim check did not drain"

finish
