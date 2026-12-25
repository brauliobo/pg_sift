#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/lifecycle.bash"

lifecycle_start "sift.async_maintenance = on
sift.max_derived_workers = 2
max_parallel_maintenance_workers = 0
sift.test_phase_gate = $G"
{
    echo '\set parts 6'
    cat "$SIFT_REPO/test/common/sql/col/f2/derived_refresh_fixture.sql"
    cat <<'SQL'
CREATE TABLE extra (id bigint, g int);
CREATE INDEX extra_col ON extra USING sift_col (id, g) WITH (preagg = 'off');
CREATE INDEX peer ON extra USING sift_preagg (g) INCLUDE (id)
    WITH (granularity = 'granule', refresh = 'async');
DELETE FROM events WHERE id % 10000 = 128;
VACUUM (FREEZE, ANALYZE) events;
ALTER INDEX totals SET (refresh = 'async');
SQL
} | sql life >/dev/null || bail "fixture"

runs() { sql life "SELECT (sift_internal.rel_observability('totals')).runs"; }
queue() { sql life "SELECT relation::regclass, priority, done, total, queued FROM sift_internal.maint_queue() ORDER BY relation"; }
drained() { [[ -z $(queue) ]]; }
wait_for drained 10 || bail "initial queue"
before=$(runs)
oid=$(sql life "SELECT 'totals'::regclass::oid")
sql life "SELECT sift._test_maint_rel_stats('totals', true)" >/dev/null || bail "watch"
enqueue_peer() { sql life "SELECT sift._test_maint_enqueue('peer', 10)" >/dev/null || bail "peer"; }
gate_hold SIFT_TEST_PHASE_DERIVED_PART
sql life "SELECT sift._test_maint_enqueue('totals', 10)" >/dev/null || bail "start"
gate_wait
diag "before urgent work $(queue)"
sql life "SELECT sift._test_maint_enqueue('extra_col', 1)" >/dev/null || bail "urgent"
gate_hold SIFT_TEST_PHASE_DERIVED_WORKER
gate_release 1
gate_wait
check "urgent work got a checkpoint" test "$(( $(runs) - before ))" -eq 1
gate_hold SIFT_TEST_PHASE_DERIVED_PART
enqueue_peer
diag "before resumed work $(queue)"
gate_release 2
gate_wait
attempts=$(sql life "SELECT attempts FROM sift._test_maint_rel_stats('totals')")
diag "attempts through second part=$attempts"
check "the resumed claim makes progress with a fresh peer waiting" test "$attempts" -eq 2
yields() { node_log life | grep -F "sift derived claim=$oid " | grep -c 'yielded=1'; }
before_peer=$(yields)
enqueue_peer
diag "resumed with peer $(queue)"
gate_release
wait_for drained 10 || bail "drain"
claims=$(( $(runs) - before ))
events=$(node_log life | grep -F "sift derived claim=$oid ")
cuts=$(( $(yields) - before_peer ))
diag "refresh runs=$claims new yields after second part=$cuts"
diag "$(sed 's/.* wal=/wal=/' <<<"$events")"
check "a fresh peer does not cut the resumed six-part refresh short" test "$cuts" -eq 0
check "summaries are valid" test "$(sql life "SELECT count(*) FROM sift.check('totals', true)")" = 0
finish
