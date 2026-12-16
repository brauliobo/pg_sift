#!/usr/bin/env bash
# Multi-quantum derived refresh transaction boundaries:
#   Force multiple small quanta on an async derived refresh; assert distinct
#   virtual transaction IDs, advancing pg_stat_activity.xact_start timestamps
#   (SetCurrentStatementStartTimestamp), and snapshot release between claims.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi

plan 6

GATE=9600
node_init dqs 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 1
sift.max_derived_workers = 1
sift.maintenance_naptime = 100
sift.vacuum_rewrite_limit = 1
maintenance_work_mem = '1MB'
max_parallel_maintenance_workers = 0
sift.test_phase_gate = $GATE
sift.test_limits = 'f2_granule_rows=64'"
node_start dqs || bail "node start failed"

sql dqs <<'SQL' >/dev/null || bail "fixture setup failed"
CREATE EXTENSION pg_sift_test CASCADE;

CREATE PROCEDURE public.dqs_flush_l1(idx regclass)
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

CREATE TABLE facts (id bigint PRIMARY KEY, grp int NOT NULL, val int NOT NULL, pad text NOT NULL);
CREATE INDEX facts_col ON facts USING sift_col (id, grp, val, pad)
	WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('facts_col', 1, NULL, 4, 10000);

INSERT INTO facts
SELECT p * 10000 + i,
       (p * 10000 + i) % 8,
       (i % 25) + 1,
       (SELECT string_agg(md5(((p * 10000 + i) * 100 + k)::text), '') FROM generate_series(1, 140) k)
FROM generate_series(0, 3) p CROSS JOIN generate_series(1, 256) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts;
CALL public.dqs_flush_l1('facts_col');

CREATE INDEX facts_pa ON facts USING sift_preagg (grp, pad) INCLUDE (val)
	WITH (granularity = 'granule', refresh = 'async', refresh_delay = 0);
SQL

pa_ready() {
	[[ $(sql dqs "SELECT count(*) FROM sift.status() WHERE relation = 'facts_pa'::regclass AND state = 'ready'") == 1 ]]
}
queue_empty() {
	[[ $(sql dqs "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'facts_pa'::regclass") == 0 ]]
}
wait_for pa_ready 30 || bail "initial facts_pa did not become ready"
wait_for queue_empty 30 || bail "initial queue did not drain"

# Gate after each completed dirty part (SIFT_TEST_PHASE_DERIVED_PART).
part_gate_id=$((GATE + $(phase SIFT_TEST_PHASE_DERIVED_PART)))
tap_tx_hold dqs gate1 "SELECT pg_advisory_lock($part_gate_id)"

# Dirty all 4 L1 parts so the refresh spans multiple 1MB-capped quanta.
sql dqs <<'SQL' >/dev/null || bail "dirtying facts failed"
DELETE FROM facts WHERE (id % 10000) IN (1, 65, 129, 193);
VACUUM (FREEZE, ANALYZE) facts;
SELECT sift._test_maint_enqueue('facts_pa', 10);
SQL

worker_at_gate() {
	[[ $(sql dqs "SELECT count(*) FROM pg_stat_activity
		WHERE backend_type = 'sift maintenance' AND wait_event = 'advisory'") == 1 ]]
}
check "quantum 1 reaches derived part gate" wait_for worker_at_gate 20

sample1=$(sql dqs "SELECT a.pid,
	extract(epoch FROM a.xact_start)::numeric(20,6),
	coalesce(a.backend_xmin::text, ''),
	l.virtualtransaction
	FROM pg_stat_activity a
	JOIN pg_locks l ON l.pid = a.pid AND l.locktype = 'virtualxid' AND l.granted
	WHERE a.backend_type = 'sift maintenance' AND a.wait_event = 'advisory'
	LIMIT 1")
IFS='|' read -r pid1 xact1 xmin1 vxid1 <<<"$sample1"
diag "quantum 1: pid=$pid1 xact_start=$xact1 xmin=$xmin1 vxid=$vxid1"

# Advance XID horizon while quantum 1 holds its snapshot, then queue gate2 behind the waiting worker (FIFO) before releasing gate1.
sql dqs "CREATE TEMP TABLE _xid_bump(x int); INSERT INTO _xid_bump VALUES (1);" >/dev/null
sleep 0.1
sql dqs "BEGIN; SELECT pg_advisory_lock($part_gate_id); SELECT pg_sleep(30); COMMIT;" >/dev/null 2>&1 &
gate2_pid=$!
wait_for "tap_tx_blocked dqs 2 advisory" 10 || bail "gate2 did not queue behind worker"
tap_tx_release gate1

worker_at_gate2() {
	[[ $(sql dqs "SELECT count(*) FROM pg_stat_activity a
		JOIN pg_locks l ON l.pid = a.pid AND l.locktype = 'virtualxid' AND l.granted
		WHERE a.backend_type = 'sift maintenance' AND a.wait_event = 'advisory'
		  AND l.virtualtransaction <> '$vxid1'") == 1 ]]
}
check "quantum 2 reaches derived part gate in a new transaction" wait_for worker_at_gate2 20

sample2=$(sql dqs "SELECT a.pid,
	extract(epoch FROM a.xact_start)::numeric(20,6),
	coalesce(a.backend_xmin::text, ''),
	l.virtualtransaction
	FROM pg_stat_activity a
	JOIN pg_locks l ON l.pid = a.pid AND l.locktype = 'virtualxid' AND l.granted
	WHERE a.backend_type = 'sift maintenance' AND a.wait_event = 'advisory'
	LIMIT 1")
IFS='|' read -r pid2 xact2 xmin2 vxid2 <<<"$sample2"
diag "quantum 2: pid=$pid2 xact_start=$xact2 xmin=$xmin2 vxid=$vxid2"

check "quanta use distinct virtual transaction IDs" test -n "$vxid1" -a -n "$vxid2" -a "$vxid1" != "$vxid2"
xact_advanced=$(sql dqs "SELECT ($xact2 > $xact1)::int")
check "xact_start advances across maintenance worker claims" test "$xact_advanced" == "1"
xmin_released=$(sql dqs "SELECT ('$xmin1' <> '' AND '$xmin2' <> '' AND '$xmin2'::text::xid8 > '$xmin1'::text::xid8)::int")
check "snapshot backend_xmin releases and advances between claims" test "$xmin_released" == "1"

# Release gate2 by cancelling its pg_sleep backend cleanly.
sql dqs "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE query LIKE '%pg_advisory_lock($part_gate_id)%' AND pid <> pg_backend_pid()" >/dev/null
wait "$gate2_pid" 2>/dev/null || true
wait_for queue_empty 30 || bail "queue did not drain after releasing gate2"

errs=$(sql dqs "SELECT count(*) FROM sift.check('facts_pa')")
check "facts_pa passes sift.check with 0 errors" test "$errs" == "0"

finish
