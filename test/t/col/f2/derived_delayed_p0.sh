#!/usr/bin/env bash
# P0-1: Delayed P0 (not_before > now) must NOT trigger p0_starving() / cap_reached
# or disable fast-slot borrowing; once P0 is genuinely due under contention,
# derived refresh preempts immediately and resumes without duplicate part rebuilds.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi

plan 8

GATE=9710
node_init ddp 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.max_derived_workers = 1
sift.maintenance_naptime = 200
max_parallel_maintenance_workers = 0
sift.test_phase_gate = $GATE
sift.test_limits = 'f2_granule_rows=64'"
node_start ddp || bail "node start failed"

sql ddp <<'SQL' >/dev/null || bail "fixture setup failed"
CREATE EXTENSION pg_sift_test CASCADE;

CREATE FUNCTION public.ddp_enqueue_ex(regclass, int4, int4, int4, int4, bool)
	RETURNS text LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_enqueue_ex';

CREATE PROCEDURE public.ddp_flush_l1(idx regclass)
LANGUAGE plpgsql AS $$
DECLARE
	p record;
	gens bigint[];
BEGIN
	PERFORM sift._test_f2_stage_flush(idx);
	FOR p IN SELECT part_id, key_lo, has_slab FROM sift._test_f2_partitions(idx) LOOP
		IF p.has_slab THEN
			PERFORM sift._test_f2_slab_flush(idx, p.part_id, p.key_lo);
		END IF;
		SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] INTO gens
		FROM sift._test_f2_parts(idx, p.part_id, p.key_lo) WHERE level = 0;
		IF gens IS NOT NULL AND cardinality(gens) > 0 THEN
			PERFORM sift._test_f2_compact(idx, p.part_id, p.key_lo, gens);
		END IF;
	END LOOP;
END $$;

CREATE TABLE facts (id bigint PRIMARY KEY, grp int NOT NULL, val int NOT NULL);
CREATE INDEX facts_col ON facts USING sift_col (id, grp, val)
	WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('facts_col', 1, NULL, 4, 1000);

INSERT INTO facts
SELECT p * 1000 + i, (p * 1000 + i) % 8, (i % 20) + 1
FROM generate_series(0, 3) p CROSS JOIN generate_series(1, 256) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts;
CALL public.ddp_flush_l1('facts_col');

CREATE INDEX facts_pa ON facts USING sift_preagg (grp) INCLUDE (val)
	WITH (granularity = 'granule', refresh = 'async', refresh_delay = 0);

CREATE TABLE urgent (id int PRIMARY KEY, v int NOT NULL);
CREATE INDEX urgent_col ON urgent USING sift_col (id, v) WITH (key_order = 'id', preagg = 'off');
INSERT INTO urgent SELECT g, g FROM generate_series(1, 64) g;
VACUUM (FREEZE, ANALYZE) urgent;
SQL

pa_ready() {
	[[ $(sql ddp "SELECT count(*) FROM sift.status() WHERE relation = 'facts_pa'::regclass AND state = 'ready'") == 1 ]]
}
queue_empty() {
	[[ $(sql ddp "SELECT count(*) FROM sift_internal.maint_queue()
		WHERE relation IN ('facts_pa'::regclass, 'urgent_col'::regclass)") == 0 ]]
}
pa_idle() {
	[[ $(sql ddp "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'facts_pa'::regclass") == 0 ]]
}
wait_for pa_ready 30 || bail "initial facts_pa did not become ready"
wait_for queue_empty 30 || bail "initial queue did not drain"

# Phase 1: 2 workers, 1 delayed P0 (15s in future), 4 dirty derived parts.
# Derived refresh must finish all 4 parts in 1 run with 0 cap_reached yields and 0 duplicates.
# Pause background maintenance on facts_pa while dirtying/vacuuming so DELETE/VACUUM
# auto-enqueues cannot race with the explicit enqueue below under heavy CI load.
sql ddp <<'SQL' >/dev/null || bail "phase 1 dirtying failed"
ALTER INDEX facts_pa SET (maintenance_enabled = off);
DELETE FROM facts WHERE (id % 1000) IN (1, 65, 129, 193);
VACUUM (FREEZE, ANALYZE) facts;
SQL
wait_for pa_idle 10 || bail "phase 1 paused queue did not drain"

runs_before=$(sql ddp "SELECT (sift_internal.rel_observability('facts_pa')).runs")
rebuilt_before=$(sql ddp "SELECT (sift_internal.rel_observability('facts_pa')).rebuilt_batches")

sql ddp <<'SQL' >/dev/null || bail "phase 1 setup failed"
SELECT public.ddp_enqueue_ex('urgent_col', 1, 0, 0, 15000, false);
ALTER INDEX facts_pa SET (maintenance_enabled = on);
SQL

check "facts_pa finishes all 4 dirty parts while P0 is delayed" wait_for pa_idle 10
p0_still_delayed=$(sql ddp "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'urgent_col'::regclass AND next_run_at > now()")
check "delayed P0 remained queued past its future deadline" test "$p0_still_delayed" -eq 1

runs_after=$(sql ddp "SELECT (sift_internal.rel_observability('facts_pa')).runs")
rebuilt_after=$(sql ddp "SELECT (sift_internal.rel_observability('facts_pa')).rebuilt_batches")
delta_runs=$((runs_after - runs_before))
delta_rebuilt=$((rebuilt_after - rebuilt_before))
diag "phase 1 (delayed P0): delta_runs=$delta_runs delta_rebuilt=$delta_rebuilt"

check "0 cap_reached yields before P0 deadline (completed in 1 run)" test "$delta_runs" -eq 1
check "4 dirty parts rebuilt without duplicates" test "$delta_rebuilt" -eq 4

# Wake the delayed P0 immediately so queue drains before Phase 2.
sql ddp "SELECT public.ddp_enqueue_ex('urgent_col', 1, 0, 0, 0, true)" >/dev/null
check "delayed P0 drains once woken" wait_for queue_empty 10

# Phase 2: Under actual contention (max_maint_workers = 1), once P0 becomes genuinely due,
# derived refresh must preempt immediately via cap_reached and resume without duplicates.
sql ddp "ALTER SYSTEM SET sift.max_maint_workers = 1" >/dev/null
pg_ctl -D "$(dir ddp)/data" reload >/dev/null
wait_for "[[ \$(sql ddp 'SHOW sift.max_maint_workers') == 1 ]]" 10 || bail "reload failed"
wait_for "[[ \$(sql ddp \"SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'sift maintenance'\") -le 1 ]]" 10 || bail "excess worker did not retire"

sql ddp <<'SQL' >/dev/null || bail "phase 2 fixture failed"
CREATE TABLE facts2 (id bigint PRIMARY KEY, grp int NOT NULL, val int NOT NULL);
CREATE INDEX facts2_col ON facts2 USING sift_col (id, grp, val)
	WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('facts2_col', 1, NULL, 4, 1000);
INSERT INTO facts2
SELECT p * 1000 + i, (p * 1000 + i) % 8, (i % 20) + 1
FROM generate_series(0, 3) p CROSS JOIN generate_series(1, 256) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts2;
CALL public.ddp_flush_l1('facts2_col');
CREATE INDEX facts2_pa ON facts2 USING sift_preagg (grp) INCLUDE (val)
	WITH (granularity = 'granule', refresh = 'async', refresh_delay = 0);
SQL

wait_for "[[ \$(sql ddp \"SELECT count(*) FROM sift.status() WHERE relation = 'facts2_pa'::regclass AND state = 'ready'\") == 1 ]]" 30 || bail "facts2_pa not ready"
wait_for "[[ \$(sql ddp \"SELECT count(*) FROM sift_internal.maint_queue() WHERE relation IN ('facts2_pa'::regclass, 'urgent_col'::regclass)\") == 0 ]]" 30 || bail "phase 2 queue not empty"

part_gate_id=$((GATE + $(phase SIFT_TEST_PHASE_DERIVED_PART)))
tap_tx_hold ddp part_gate "SELECT pg_advisory_lock($part_gate_id)"

runs_before=$(sql ddp "SELECT (sift_internal.rel_observability('facts2_pa')).runs")
rebuilt_before=$(sql ddp "SELECT (sift_internal.rel_observability('facts2_pa')).rebuilt_batches")

sql ddp <<'SQL' >/dev/null || bail "phase 2 dirtying failed"
DELETE FROM facts2 WHERE (id % 1000) IN (2, 66, 130, 194);
VACUUM (FREEZE, ANALYZE) facts2;
SELECT sift._test_maint_enqueue('facts2_pa', 10);
SQL

worker_at_part_gate() {
	[[ $(sql ddp "SELECT count(*) FROM pg_stat_activity
		WHERE backend_type = 'sift maintenance' AND wait_event = 'advisory'") == 1 ]]
}
wait_for worker_at_part_gate 20 || bail "worker did not hit part gate"

# Enqueue a genuinely due P0 while the sole worker is paused after part 1.
sql ddp "SELECT sift._test_maint_enqueue('urgent_col', 1)" >/dev/null || bail "P0 enqueue failed"
tap_tx_release part_gate

check "queue drains cleanly after immediate P0 preemption" wait_for "[[ \$(sql ddp \"SELECT count(*) FROM sift_internal.maint_queue() WHERE relation IN ('facts2_pa'::regclass, 'urgent_col'::regclass)\") == 0 ]]" 20
runs_after=$(sql ddp "SELECT (sift_internal.rel_observability('facts2_pa')).runs")
rebuilt_after=$(sql ddp "SELECT (sift_internal.rel_observability('facts2_pa')).rebuilt_batches")
delta_runs=$((runs_after - runs_before))
delta_rebuilt=$((rebuilt_after - rebuilt_before))
diag "phase 2 (due P0): delta_runs=$delta_runs delta_rebuilt=$delta_rebuilt"

check "due P0 triggered immediate cap_reached preemption (>= 2 runs)" test "$delta_runs" -ge 2
check "phase 2 rebuilt exactly 4 dirty parts without duplicates" test "$delta_rebuilt" -eq 4

finish
