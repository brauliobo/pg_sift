#!/usr/bin/env bash
# P0-3: Dynamic workers (without shared_preload_libraries) must NOT self-wake or wake peers
# continuously when 1 cold slot is occupied and another cold job is blocked by cold_cap_hit.
# Assert: 0 self-wakes, 0 redundant peer wakes, <= 6 idle rounds/s at 200ms nap, <= 50ms CPU over 2s.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi

plan 6

GATE=9720
# Intentionally NO shared_preload_libraries (dynamic mode!).
node_init dic 1 "autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.max_derived_workers = 1
sift.maintenance_naptime = 200
max_parallel_maintenance_workers = 0
sift.test_phase_gate = $GATE
sift.test_limits = 'f2_granule_rows=64'"
node_start dic || bail "node start failed"

sql dic <<'SQL' >/dev/null || bail "fixture setup failed"
CREATE EXTENSION pg_sift_test CASCADE;

CREATE FUNCTION public.dic_idle_diag(bool, OUT self_wakes int8, OUT peer_wakes int8, OUT idle_rounds int8)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_idle_diag';

CREATE PROCEDURE public.dic_flush_l1(idx regclass)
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

CREATE TABLE t1 (id bigint PRIMARY KEY, grp int NOT NULL, val int NOT NULL);
CREATE INDEX t1_col ON t1 USING sift_col (id, grp, val) WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('t1_col', 1, NULL, 2, 1000);
INSERT INTO t1 SELECT p * 1000 + i, i % 4, i FROM generate_series(0, 1) p CROSS JOIN generate_series(1, 128) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) t1;
CALL public.dic_flush_l1('t1_col');
CREATE INDEX t1_pa ON t1 USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'granule', refresh = 'async', refresh_delay = 0);

CREATE TABLE t2 (id bigint PRIMARY KEY, v int NOT NULL);
CREATE INDEX t2_col ON t2 USING sift_col (id, v) WITH (key_order = 'id', preagg = 'off');
INSERT INTO t2 SELECT g, g FROM generate_series(1, 64) g;
VACUUM (FREEZE, ANALYZE) t2;
SQL

wait_for "[[ \$(sql dic \"SELECT count(*) FROM sift.status() WHERE relation = 't1_pa'::regclass AND state = 'ready'\") == 1 ]]" 30 || bail "t1_pa not ready"
wait_for "[[ \$(sql dic \"SELECT count(*) FROM sift_internal.maint_queue()\") == 0 ]]" 30 || bail "initial queue not empty"

# Gate t1_pa right after part 1 so worker 1 occupies the sole cold slot (maxw=2, reserve=1).
part_gate_id=$((GATE + $(phase SIFT_TEST_PHASE_DERIVED_PART)))
tap_tx_hold dic cold_gate "SELECT pg_advisory_lock($part_gate_id)"

sql dic <<'SQL' >/dev/null || bail "trigger failed"
DELETE FROM t1 WHERE (id % 1000) = 1;
VACUUM (FREEZE, ANALYZE) t1;
SELECT sift._test_maint_enqueue('t1_pa', 10);
SQL

worker_gated() {
	[[ $(sql dic "SELECT count(*) FROM pg_stat_activity
		WHERE backend_type = 'sift maintenance' AND wait_event = 'advisory'") == 1 ]]
}
wait_for worker_gated 20 || bail "worker 1 did not reach cold gate"

# Enqueue a P0 job to spawn worker 2 on the same DB, then enqueue a blocked cold job (compact_l2 = 11).
sql dic "SELECT sift._test_maint_enqueue('t2_col', 1)" >/dev/null || bail "P0 spawn trigger failed"
sql dic "SELECT sift._test_maint_enqueue('t2_col', 11)" >/dev/null || bail "cold enqueue failed"

two_workers() {
	[[ $(sql dic "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'sift maintenance'") == 2 ]]
}
check "2 dynamic maintenance workers active (1 cold busy, 1 idle)" wait_for two_workers 10

idle_pid=$(sql dic "SELECT pid FROM pg_stat_activity
	WHERE backend_type = 'sift maintenance' AND coalesce(wait_event, '') <> 'advisory' LIMIT 1")
[[ -n $idle_pid ]] || bail "could not identify idle worker pid"

proc_cpu_ticks() {
	local pid=$1
	if [[ -r /proc/$pid/stat ]]; then
		awk '{print $14 + $15}' "/proc/$pid/stat" 2>/dev/null || echo 0
	else
		echo 0
	fi
}

clk_tck=$(getconf CLK_TCK 2>/dev/null || echo 100)
# Reset idle diagnostics and sample CPU ticks over a 2-second idle window.
sql dic "SELECT * FROM public.dic_idle_diag(true)" >/dev/null
ticks_before=$(proc_cpu_ticks "$idle_pid")
sleep 2
ticks_after=$(proc_cpu_ticks "$idle_pid")
diag_row=$(sql dic "SELECT self_wakes || ' ' || peer_wakes || ' ' || idle_rounds FROM public.dic_idle_diag(false)")
read -r self_wakes peer_wakes idle_rounds <<< "$diag_row"

cpu_ms=$(( (ticks_after - ticks_before) * 1000 / clk_tck ))
diag "2s idle window (pid=$idle_pid): self_wakes=$self_wakes peer_wakes=$peer_wakes idle_rounds=$idle_rounds cpu_ms=${cpu_ms}ms"

check "0 self-wakes during idle dispatch" test "$self_wakes" -eq 0
check "0 redundant peer wakes during idle dispatch" test "$peer_wakes" -eq 0
check "<= 6 idle rounds/s (<= 12 over 2s at 200ms nap)" test "$idle_rounds" -le 12
check "<= 50ms CPU per idle worker over 2s" test "$cpu_ms" -le 50

tap_tx_release cold_gate
check "queue drains cleanly after releasing cold gate" wait_for "[[ \$(sql dic \"SELECT count(*) FROM sift_internal.maint_queue()\") == 0 ]]" 20

finish
