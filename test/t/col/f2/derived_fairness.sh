#!/usr/bin/env bash
# Fair derived scheduling (Lane M2-A):
#   With max_maint_workers = 2 and max_derived_workers = 1, a gated heavy sift_scope
#   rebuild must NOT starve 7 sibling incremental derived refreshes; bounded incremental
#   quanta borrow the idle fast slot when P0 demand is absent and finish before the rebuild.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 7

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

incr_all_served() {
	[[ $(sql df "SELECT count(*) FROM unnest(ARRAY['pa_1'::regclass,'pa_2'::regclass,'pa_3'::regclass,'pa_4'::regclass,
	                                              'pa_5'::regclass,'pa_6'::regclass,'pa_7'::regclass]) r
		WHERE (sift_internal.rel_observability(r)).runs > 0
		  AND NOT EXISTS (SELECT FROM sift_internal.maint_queue() q WHERE q.relation = r)") == 7 ]] &&
	[[ $(sql df "SELECT coalesce(sum((sift_internal.rel_observability(r)).runs), 0) - $before_runs
		FROM unnest(ARRAY['pa_1'::regclass,'pa_2'::regclass,'pa_3'::regclass,'pa_4'::regclass,
		                  'pa_5'::regclass,'pa_6'::regclass,'pa_7'::regclass]) r") -ge 7 ]]
}
check "all 7 incremental derived jobs complete while heavy scope rebuild is still gated" wait_for incr_all_served 20

# Confirm the heavy rebuild has NOT finished yet while all 7 incremental jobs already ran.
scope_still_active=$(sql df "SELECT count(*) FROM sift_internal.maint_queue()
	WHERE relation = 'metrics_scope'::regclass AND NOT queued")
scope_runs_mid=$(sql df "SELECT (sift_internal.rel_observability('metrics_scope')).runs")
check "heavy scope rebuild is still in-flight after all 7 incremental jobs finished" \
	test "$scope_still_active|$scope_runs_mid" == "1|$scope_runs_before"

# Release the gate and verify the heavy rebuild completes cleanly.
tap_tx_release scope_gate
check "queue drains cleanly after releasing scope rebuild gate" wait_for queue_empty 30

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

finish
