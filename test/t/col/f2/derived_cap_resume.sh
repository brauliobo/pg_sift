#!/usr/bin/env bash
# Productive cap_reached capacity yielding:
#   With max_maint_workers = 1, inject P0 demand right after a derived refresh
#   completes a dirty part. Assert the yield commits the checkpoint, returns MORE,
#   serves the P0 job, and the next claim resumes from the checkpoint without
#   rebuilding the already-completed part.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi

plan 6

GATE=9700
node_init dcr 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 1
sift.max_derived_workers = 1
sift.maintenance_naptime = 200
max_parallel_maintenance_workers = 0
sift.test_phase_gate = $GATE
sift.test_limits = 'f2_granule_rows=64'"
node_start dcr || bail "node start failed"

sql dcr <<'SQL' >/dev/null || bail "fixture setup failed"
CREATE EXTENSION pg_sift_test CASCADE;

CREATE FUNCTION public.dcr_v3_state(
	regclass,
	OUT v3 bool, OUT levels int, OUT nleaves int,
	OUT validated_version bigint, OUT validated_count int,
	OUT resume_src_gen bigint, OUT resume_granule int)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_derived_v3_state';

CREATE PROCEDURE public.dcr_flush_l1(idx regclass)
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
CALL public.dcr_flush_l1('facts_col');

CREATE INDEX facts_pa ON facts USING sift_preagg (grp) INCLUDE (val)
	WITH (granularity = 'granule', refresh = 'async', refresh_delay = 0);

-- Separate table to generate genuine P0 slab_flush demand.
CREATE TABLE urgent (id int PRIMARY KEY, v int NOT NULL);
CREATE INDEX urgent_col ON urgent USING sift_col (id, v) WITH (key_order = 'id', preagg = 'off');
INSERT INTO urgent SELECT g, g FROM generate_series(1, 64) g;
VACUUM (FREEZE, ANALYZE) urgent;
SQL

pa_ready() {
	[[ $(sql dcr "SELECT count(*) FROM sift.status() WHERE relation = 'facts_pa'::regclass AND state = 'ready'") == 1 ]]
}
queue_empty() {
	[[ $(sql dcr "SELECT count(*) FROM sift_internal.maint_queue()
		WHERE relation IN ('facts_pa'::regclass, 'urgent_col'::regclass)") == 0 ]]
}
wait_for pa_ready 30 || bail "initial facts_pa did not become ready"
wait_for queue_empty 30 || bail "initial queue did not drain"

# Gate right after dirty part 1 finishes (sift_maint_stage -> SIFT_TEST_PHASE_DERIVED_PART).
part_gate_id=$((GATE + $(phase SIFT_TEST_PHASE_DERIVED_PART)))
tap_tx_hold dcr part_gate "SELECT pg_advisory_lock($part_gate_id)"

runs_before=$(sql dcr "SELECT (sift_internal.rel_observability('facts_pa')).runs")
rebuilt_before=$(sql dcr "SELECT (sift_internal.rel_observability('facts_pa')).rebuilt_batches")
rescanned_before=$(sql dcr "SELECT value FROM sift.stats() WHERE name = 'base_rows_rescanned'")

# Dirty all 4 L1 parts (each part has 4 granules = 252 live rows after delete -> 1008 rows total).
# Hold refresh = 'manual' across DELETE + VACUUM so background refresh cannot race with
# VACUUM's relation hold on facts_col, then switch back to async and enqueue facts_pa.
sql dcr <<'SQL' >/dev/null || bail "dirtying facts failed"
ALTER INDEX facts_pa SET (refresh = 'manual');
DELETE FROM facts WHERE (id % 1000) IN (1, 65, 129, 193);
VACUUM (FREEZE, ANALYZE) facts;
ALTER INDEX facts_pa SET (refresh = 'async');
SELECT sift._test_maint_enqueue('facts_pa', 10);
SQL

worker_at_part_gate() {
	[[ $(sql dcr "SELECT count(*) FROM pg_stat_activity
		WHERE backend_type = 'sift maintenance' AND wait_event = 'advisory'") == 1 ]]
}
check "derived refresh pauses right after completing dirty part 1" wait_for worker_at_part_gate 20

# Inject P0 slab_flush demand while the single maintenance worker is paused after part 1.
# Also hold a relation lock on urgent_col briefly? No: we want P0 to stay queued until
# facts_pa yields, then P0 runs immediately and completes!
sql dcr "SELECT sift._test_maint_enqueue('urgent_col', 1)" >/dev/null || bail "P0 enqueue failed"

# Release the gate: facts_pa must see p0_starving(), commit part 1 as a checkpoint,
# return MORE (incrementing runs), yield to urgent_col P0, and then resume from part 2!
tap_tx_release part_gate
check "queue drains cleanly after productive cap_reached yield" wait_for queue_empty 30

runs_after=$(sql dcr "SELECT (sift_internal.rel_observability('facts_pa')).runs")
rebuilt_after=$(sql dcr "SELECT (sift_internal.rel_observability('facts_pa')).rebuilt_batches")
rescanned_after=$(sql dcr "SELECT value FROM sift.stats() WHERE name = 'base_rows_rescanned'")
delta_runs=$((runs_after - runs_before))
delta_rebuilt=$((rebuilt_after - rebuilt_before))
delta_rescanned=$((rescanned_after - rescanned_before))
diag "after cap_reached yield+resume: delta_runs=$delta_runs delta_rebuilt=$delta_rebuilt delta_rescanned=$delta_rescanned"

# Productive cap_reached yield commits part 1 in claim 1 and resumes parts 2..4 in claim 2 (>= 2 committed runs).
check "cap_reached yield committed checkpoint and resumed in a second run" test "$delta_runs" -ge 2
# Only the 4 dirty parts were rebuilt (part 1 was NOT rebuilt a second time).
check "already-completed part 1 was not rebuilt after cap_reached yield" test "$delta_rebuilt" -eq 4
# Total rescanned rows <= 4 parts * 256 rows = 1024 (rebuilding part 1 would rescan >= 1280).
check "no redundant base row rescanning across checkpoint resume" test "$delta_rescanned" -le 1024

expected_sum=$(sql dcr "SET enable_seqscan = on; SET sift.enable_agg = off; SELECT sum(val) FROM facts" | tail -n 1)
actual_sum=$(sql dcr "SET enable_seqscan = off; SELECT sum(s) FROM (SELECT grp, sum(val) AS s FROM facts GROUP BY grp) q" | tail -n 1)
errs=$(sql dcr "SELECT count(*) FROM sift.check('facts_pa')")
check "facts_pa matches seqscan and passes sift.check" test "$actual_sum" == "$expected_sum" -a "$errs" == "0"

finish
