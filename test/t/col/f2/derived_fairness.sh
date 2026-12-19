#!/usr/bin/env bash
# Fair derived scheduling:
#   With max_maint_workers = 2 and max_derived_workers = 1, a gated heavy sift_scope rebuild holds
#   the only derived permit: 7 sibling refreshes wait for it while the idle slot still serves other
#   work, and all of them run once the rebuild's quantum ends.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 12

GATE=9500
node_init df 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.max_derived_workers = 1
sift.maintenance_naptime = 200
sift.test_phase_gate = $GATE
sift.test_limits = 'f2_granule_rows=64'"
node_start df || bail "node start failed"

sql df "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE groups (tenant int NOT NULL, grp int NOT NULL, PRIMARY KEY (tenant, grp))" \
	"INSERT INTO groups SELECT (g % 4) + 1, g FROM generate_series(1, 16) g" \
	"CREATE TABLE metrics (id int PRIMARY KEY, grp int NOT NULL, event_date date NOT NULL, val int NOT NULL)" \
	"INSERT INTO metrics SELECT g, (g % 16) + 1, date '2025-01-01' + (g % 10), (g % 50) + 1 FROM generate_series(1, 1024) g" \
	"VACUUM (FREEZE, ANALYZE) metrics" \
	"CREATE INDEX metrics_col ON metrics USING sift_col (id, grp, event_date, val) WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid')" \
	"CREATE INDEX metrics_scope ON metrics USING sift_scope (grp, event_date) WITH (pairs = 'groups(grp, tenant) using groups_pkey', measures = 'val', refresh = 'async', refresh_delay = 0)" \
	"CREATE TABLE other_metrics (id int PRIMARY KEY, val int NOT NULL)" \
	"INSERT INTO other_metrics SELECT g, g FROM generate_series(1, 64) g" \
	"CREATE INDEX other_col ON other_metrics USING sift_col (id, val) WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid')" \
	>/dev/null || bail "base and scope setup failed"

for i in $(seq 1 7); do
	sql df "CREATE INDEX pa_$i ON metrics USING sift_preagg (grp) WITH (granularity = 'granule', measures = 'sum(val)', refresh = 'async', refresh_delay = 0)" \
		>/dev/null || bail "pa_$i setup failed"
done

all_ready() {
	[[ $(sql df "SELECT count(*) FROM sift.status()
		WHERE relation IN ('metrics_scope'::regclass,'pa_1'::regclass,'pa_2'::regclass,'pa_3'::regclass,
		                   'pa_4'::regclass,'pa_5'::regclass,'pa_6'::regclass,'pa_7'::regclass)
		  AND state = 'ready'") == 8 ]]
}
queue_empty() {
	[[ $(sql df "SELECT count(*) FROM sift_internal.maint_queue()
		WHERE relation IN ('metrics_scope'::regclass,'pa_1'::regclass,'pa_2'::regclass,'pa_3'::regclass,
		                   'pa_4'::regclass,'pa_5'::regclass,'pa_6'::regclass,'pa_7'::regclass)") == 0 ]]
}
wait_for all_ready 30 || bail "initial derived indexes did not become ready"
wait_for queue_empty 30 || bail "initial queue did not drain"

before_runs=$(sql df "SELECT coalesce(sum((sift_internal.rel_observability(r)).runs), 0)
	FROM unnest(ARRAY['pa_1'::regclass,'pa_2'::regclass,'pa_3'::regclass,'pa_4'::regclass,
	                  'pa_5'::regclass,'pa_6'::regclass,'pa_7'::regclass]) r")
scope_runs_before=$(sql df "SELECT (sift_internal.rel_observability('metrics_scope')).runs")

# Gate the heavy sift_scope rebuild after its 1st quantum (phase = scope_refresh, done > 0).
scope_gate_id=$((GATE + $(phase SIFT_F2_GATE_SCOPE)))
tap_tx_hold df scope_gate "SELECT pg_advisory_lock($scope_gate_id)"

# Trigger a heavy rebuild of metrics_scope by truncating and repopulating groups.
sql df "TRUNCATE groups" \
	"INSERT INTO groups SELECT ((g + 1) % 4) + 1, g FROM generate_series(1, 16) g" \
	"SELECT sift._test_maint_enqueue('metrics_scope', 10)" >/dev/null || bail "scope rebuild trigger failed"

scope_gated() {
	[[ $(sql df "SELECT count(*) FROM sift_internal.maint_queue()
		WHERE relation = 'metrics_scope'::regclass AND NOT queued AND phase = 'scope_refresh'") == 1 ]]
}
check "heavy scope rebuild starts and reaches scope_refresh gate" wait_for scope_gated 20
tap_tx_wait_blocked df || bail "scope rebuild worker did not reach SIFT_F2_GATE_SCOPE"

# While the heavy rebuild is gated, enqueue 7 incremental derived jobs.
sql df "INSERT INTO metrics SELECT g, (g % 16) + 1, date '2025-01-01' + (g % 10), 10 FROM generate_series(1025, 1152) g" \
	"SELECT sift._test_maint_enqueue(r, 10)
	 FROM unnest(ARRAY['pa_1'::regclass,'pa_2'::regclass,'pa_3'::regclass,'pa_4'::regclass,
	                   'pa_5'::regclass,'pa_6'::regclass,'pa_7'::regclass]) r" >/dev/null || bail "enqueue 7 incremental jobs failed"

derived_runs() {
	sql df "SELECT coalesce(sum((sift_internal.rel_observability(r)).runs), 0) - $before_runs
		FROM unnest(ARRAY['pa_1'::regclass,'pa_2'::regclass,'pa_3'::regclass,'pa_4'::regclass,
		                  'pa_5'::regclass,'pa_6'::regclass,'pa_7'::regclass]) r"
}
incr_all_served() {
	[[ $(sql df "SELECT count(*) FROM unnest(ARRAY['pa_1'::regclass,'pa_2'::regclass,'pa_3'::regclass,'pa_4'::regclass,
	                                              'pa_5'::regclass,'pa_6'::regclass,'pa_7'::regclass]) r
		WHERE (sift_internal.rel_observability(r)).runs > 0
		  AND NOT EXISTS (SELECT FROM sift_internal.maint_queue() q WHERE q.relation = r)") == 7 ]] &&
	[[ $(derived_runs) -ge 7 ]]
}

# A flush of an independent base index is served on the idle slot while the siblings wait for the derived permit.
completed_before=$(sql df "SELECT (sift._test_maint_stats()).completed")
sql df "SELECT sift._test_maint_enqueue('other_col', 1)" >/dev/null || bail "enqueue flush failed"
flush_served() { [[ $(sql df "SELECT (sift._test_maint_stats()).completed") -gt $completed_before ]]; }
check "the idle slot serves a flush while the siblings wait for the derived permit" wait_for flush_served 20

# The gated rebuild is the only derived refresh in flight: no sibling ran or was claimed beside it.
derived_active=$(sql df "SELECT count(*) FILTER (WHERE relation = 'metrics_scope'::regclass) || '|' || count(*)
	FROM sift_internal.maint_queue() WHERE NOT queued AND relation IN ('metrics_scope'::regclass,'pa_1'::regclass,
	'pa_2'::regclass,'pa_3'::regclass,'pa_4'::regclass,'pa_5'::regclass,'pa_6'::regclass,'pa_7'::regclass)")
scope_runs_mid=$(sql df "SELECT (sift_internal.rel_observability('metrics_scope')).runs")
check "the gated scope rebuild holds the only derived permit" \
	test "$derived_active|$scope_runs_mid|$(derived_runs)" == "1|1|$scope_runs_before|0"

# Release the gate: the siblings get their turn and the rebuild completes.
tap_tx_release scope_gate
drained_and_served() { queue_empty && incr_all_served; }
check "queue drains and all 7 siblings ran after releasing the scope rebuild gate" wait_for drained_and_served 30

scope_runs_after=$(sql df "SELECT (sift_internal.rel_observability('metrics_scope')).runs")
check "heavy scope rebuild recorded completion after gate release" test "$scope_runs_after" -gt "$scope_runs_before"

healthy=$(sql df "SELECT count(*) FROM sift.status()
	WHERE relation IN ('metrics_scope'::regclass,'pa_1'::regclass,'pa_2'::regclass,'pa_3'::regclass,
	                   'pa_4'::regclass,'pa_5'::regclass,'pa_6'::regclass,'pa_7'::regclass)
	  AND state = 'ready' AND maint_failures = 0")
check "all 8 derived indexes are ready with zero maintenance failures" test "$healthy" == "8"

expected_sum=$(sql df "SET enable_seqscan = on; SET sift.enable_agg = off; SELECT sum(val) FROM metrics" | tail -n 1)
actual_sum=$(sql df "SET enable_seqscan = off; SELECT sum(s) FROM (SELECT grp, sum(val) AS s FROM metrics GROUP BY grp) q" | tail -n 1)
check "derived preagg answers match seqscan after fair scheduling" test "$actual_sum" == "$expected_sum"

# Part 2: 1 available heavy slot (max_maint_workers = 1, max_derived_workers = 1, NO fast-slot borrowing),
# a multi-quantum global preagg refresh, and 7 sibling derived jobs -> bounded round-robin service order.
GATE2=9520
node_init df1 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 1
sift.max_derived_workers = 1
sift.maintenance_naptime = 200
sift.vacuum_rewrite_limit = 1
maintenance_work_mem = '1MB'
max_parallel_maintenance_workers = 0
sift.test_phase_gate = $GATE2
sift.test_limits = 'f2_granule_rows=64'"
node_start df1 || bail "df1 node start failed"

sql df1 <<'SQL' >/dev/null || bail "df1 fixture setup failed"
CREATE EXTENSION pg_sift_test CASCADE;

CREATE PROCEDURE public.df1_flush_l1(idx regclass)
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

CREATE TABLE items (id bigint PRIMARY KEY, grp int NOT NULL, val int NOT NULL, pad text NOT NULL);
CREATE INDEX items_col ON items USING sift_col (id, grp, val, pad)
	WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('items_col', 1, NULL, 6, 10000);

INSERT INTO items
SELECT p * 10000 + i,
       (p * 10000 + i) % 8,
       (i % 25) + 1,
       (SELECT string_agg(md5(((p * 10000 + i) * 100 + k)::text), '') FROM generate_series(1, 140) k)
FROM generate_series(0, 5) p CROSS JOIN generate_series(1, 256) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) items;
CALL public.df1_flush_l1('items_col');

CREATE INDEX items_global ON items USING sift_preagg (grp, pad) INCLUDE (val)
	WITH (granularity = 'global', refresh = 'async', refresh_delay = 0);
SQL

for i in $(seq 1 7); do
	sql df1 "CREATE INDEX sib_$i ON items USING sift_preagg (grp) WITH (granularity = 'granule', measures = 'sum(val)', refresh = 'async', refresh_delay = 0)" \
		>/dev/null || bail "sib_$i setup failed"
done

df1_all_ready() {
	[[ $(sql df1 "SELECT count(*) FROM sift.status()
		WHERE relation IN ('items_global'::regclass,'sib_1'::regclass,'sib_2'::regclass,'sib_3'::regclass,
		                   'sib_4'::regclass,'sib_5'::regclass,'sib_6'::regclass,'sib_7'::regclass)
		  AND state = 'ready'") == 8 ]]
}
df1_queue_empty() {
	[[ $(sql df1 "SELECT count(*) FROM sift_internal.maint_queue()
		WHERE relation IN ('items_global'::regclass,'sib_1'::regclass,'sib_2'::regclass,'sib_3'::regclass,
		                   'sib_4'::regclass,'sib_5'::regclass,'sib_6'::regclass,'sib_7'::regclass)") == 0 ]]
}
wait_for df1_all_ready 30 || bail "df1 initial derived indexes did not become ready"
wait_for df1_queue_empty 30 || bail "df1 initial queue did not drain"

sib_runs_before=$(sql df1 "SELECT coalesce(sum((sift_internal.rel_observability(r)).runs), 0)
	FROM unnest(ARRAY['sib_1'::regclass,'sib_2'::regclass,'sib_3'::regclass,'sib_4'::regclass,
	                  'sib_5'::regclass,'sib_6'::regclass,'sib_7'::regclass]) r")
global_runs_before=$(sql df1 "SELECT (sift_internal.rel_observability('items_global')).runs")

# Gate items_global after its first completed dirty part, enqueue all 7 siblings behind it,
# then release so the single heavy worker must round-robin without fast-slot borrowing.
# Hold siblings with maintenance_enabled = off across DELETE+VACUUM so VACUUM cannot run a sibling
# onto the single heavy slot ahead of items_global and block it on the shared derived part gate.
for i in $(seq 1 7); do
	sql df1 "ALTER INDEX sib_$i SET (maintenance_enabled = off)" >/dev/null || bail "sib_$i maint off failed"
done
part_gate2_id=$((GATE2 + $(phase SIFT_TEST_PHASE_DERIVED_PART)))
tap_tx_hold df1 g2_hold "SELECT pg_advisory_lock($part_gate2_id)"

sql df1 <<'SQL' >/dev/null || bail "df1 dirtying failed"
DELETE FROM items WHERE (id % 10000) IN (1, 65, 129, 193);
VACUUM (FREEZE, ANALYZE) items;
SELECT sift._test_maint_enqueue('items_global', 10);
SQL

df1_global_gated() {
	[[ $(sql df1 "SELECT count(*) FROM pg_stat_activity
		WHERE backend_type = 'sift maintenance' AND wait_event = 'advisory'") == 1 ]] &&
	[[ $(sql df1 "SELECT count(*) FROM sift_internal.maint_queue()
		WHERE relation = 'items_global'::regclass AND NOT queued") == 1 ]]
}
check "single-slot multi-quantum global preagg reaches derived part gate" wait_for df1_global_gated 20

# Enqueue 7 sibling derived jobs while items_global holds the single heavy slot.
for i in $(seq 1 7); do
	sql df1 "ALTER INDEX sib_$i SET (maintenance_enabled = on)" >/dev/null || bail "sib_$i maint on failed"
done
sql df1 "SELECT sift._test_maint_enqueue(r, 10)
	FROM unnest(ARRAY['sib_1'::regclass,'sib_2'::regclass,'sib_3'::regclass,'sib_4'::regclass,
	                  'sib_5'::regclass,'sib_6'::regclass,'sib_7'::regclass]) r" >/dev/null || bail "enqueue 7 siblings failed"

# Release gate: items_global commits quantum 1 (MORE), yields to siblings on the single heavy slot,
# and all 7 siblings + remaining global preagg quanta complete cleanly.
tap_tx_release g2_hold
check "single-slot queue drains cleanly for global preagg and 7 siblings" wait_for df1_queue_empty 30

global_runs_after=$(sql df1 "SELECT (sift_internal.rel_observability('items_global')).runs")
sib_runs_after=$(sql df1 "SELECT coalesce(sum((sift_internal.rel_observability(r)).runs), 0)
	FROM unnest(ARRAY['sib_1'::regclass,'sib_2'::regclass,'sib_3'::regclass,'sib_4'::regclass,
	                  'sib_5'::regclass,'sib_6'::regclass,'sib_7'::regclass]) r")
diag "single-slot fairness: global_runs=$((global_runs_after - global_runs_before)) sib_runs=$((sib_runs_after - sib_runs_before))"
check "global preagg executed across multiple quanta on single heavy slot" test "$((global_runs_after - global_runs_before))" -ge 2
check "all 7 sibling derived jobs served on single heavy slot without fast-slot borrowing" test "$((sib_runs_after - sib_runs_before))" -ge 7

df1_healthy=$(sql df1 "SELECT count(*) FROM sift.status()
	WHERE relation IN ('items_global'::regclass,'sib_1'::regclass,'sib_2'::regclass,'sib_3'::regclass,
	                   'sib_4'::regclass,'sib_5'::regclass,'sib_6'::regclass,'sib_7'::regclass)
	  AND state = 'ready' AND maint_failures = 0")
df1_expected=$(sql df1 "SET enable_seqscan = on; SET sift.enable_agg = off; SELECT sum(val) FROM items" | tail -n 1)
df1_actual=$(sql df1 "SET enable_seqscan = off; SELECT sum(s) FROM (SELECT grp, sum(val) AS s FROM items GROUP BY grp) q" | tail -n 1)
check "single-slot global preagg and 7 siblings are ready with exact parity" test "$df1_healthy" == "8" -a "$df1_actual" == "$df1_expected"

finish
