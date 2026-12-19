#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing'; exit 0; fi

plan 10
node_init lag 1 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.max_derived_workers = 1
sift.derived_refresh_delay = '3s'
sift.maintenance_naptime = 200
max_parallel_maintenance_workers = 0"
node_start lag || bail "start"
sql lag "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension"

# Part 1: Per-index derived_lag in sift.health() when exact_budget is false (>32 partitions)
sql lag <<'SQL' >/dev/null || bail "part1 fixture"
SET sift.async_maintenance = off;
CREATE TABLE items (id bigint PRIMARY KEY, grp int NOT NULL, val int NOT NULL);
CREATE INDEX items_base ON items USING sift_col (grp, id, val) WITH (key_order = 'grp', preagg = 'off');
SELECT sift._test_f2_split_many('items_base', 1, NULL, 35, 1);
INSERT INTO items SELECT g, g % 40, g % 100 FROM generate_series(1, 2000) g;
SELECT sift._test_f2_slab_flush('items_base', part_id, key_lo) FROM sift._test_f2_partitions('items_base');
CREATE TABLE pairs (member_id int, group_id int, PRIMARY KEY (member_id, group_id));
INSERT INTO pairs SELECT g, g % 4 FROM generate_series(0, 39) g;
CREATE INDEX items_pa1 ON items USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'granule', refresh = 'manual');
CREATE INDEX items_pa2 ON items USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'part', refresh = 'manual');
CREATE INDEX items_sc1 ON items USING sift_scope (grp) WITH (base = 'items_base', pairs = 'pairs(member_id, group_id)', measures = 'val', refresh = 'manual');

INSERT INTO items VALUES (2001, 1, 10);
INSERT INTO items VALUES (2002, 2, 20);
INSERT INTO items VALUES (2003, 3, 30);
SQL

lag_of() {
	sql lag "SELECT coalesce(
		(SELECT (regexp_match(detail, '([0-9]+) manifest version'))[1]::bigint
		 FROM sift.health('$1'::regclass) WHERE check_name = 'derived_lag'), 0)"
}

pa1_before=$(lag_of items_pa1)
pa2_before=$(lag_of items_pa2)
sc1_before=$(lag_of items_sc1)
diag "before maintain: pa1=$pa1_before pa2=$pa2_before sc1=$sc1_before"
check "all derived indexes lag after base DML" test "$pa1_before" -gt 0 -a "$pa2_before" -gt 0 -a "$sc1_before" -gt 0

sql lag "SET sift.async_maintenance = off" "SELECT sift.maintain('items_pa1')" >/dev/null || bail "maintain pa1"
pa1_after=$(lag_of items_pa1)
pa2_after=$(lag_of items_pa2)
diag "after maintain pa1: pa1=$pa1_after pa2=$pa2_after"
check "refreshed preagg lag drops to 0" test "$pa1_after" -eq 0
check "unrefreshed preagg still lags and differs" test "$pa2_after" -gt 0 -a "$pa1_after" -ne "$pa2_after"

sql lag "SET sift.async_maintenance = off" "SELECT sift.maintain('items_sc1')" >/dev/null || bail "maintain sc1"
sc1_after=$(lag_of items_sc1)
diag "after maintain sc1: sc1=$sc1_after pa2=$pa2_after"
check "refreshed scope lag drops to 0" test "$sc1_after" -eq 0

# Part 2: Steady small DML + VACUUM + scope read under derived_refresh_delay=3s
sql lag <<'SQL' >/dev/null || bail "part2 enable async"
SET sift.async_maintenance = off;
SELECT sift.maintain('items_pa2');
ALTER INDEX items_base SET (maintenance_enabled = off);
ALTER INDEX items_pa1 SET (refresh = 'async');
ALTER INDEX items_pa2 SET (refresh = 'async');
ALTER INDEX items_sc1 SET (refresh = 'async');
SQL

runs_of() {
	sql lag "SELECT runs FROM sift_internal.rel_observability('$1'::regclass)"
}

pa1_r0=$(runs_of items_pa1)
pa2_r0=$(runs_of items_pa2)
sc1_r0=$(runs_of items_sc1)

# Steady small DML + VACUUM + scope read within the 3s delay window (total ~1.4s < 3s)
for i in $(seq 1 6); do
	sql lag "INSERT INTO items VALUES ($((3000 + i)), $((i % 40)), $i)" >/dev/null || bail "dml $i"
	if (( i == 2 )); then
		sql lag "VACUUM items" >/dev/null || bail "vacuum"
	fi
	if (( i == 4 )); then
		sql lag "SET sift.agg_force = on; SELECT count(*), sum(val) FROM items WHERE grp IN (SELECT member_id FROM pairs WHERE group_id = 1)" >/dev/null || bail "scope query"
	fi
	sleep 0.2
done

pa1_r1=$(runs_of items_pa1)
sc1_r1=$(runs_of items_sc1)
queued_wait=$(sql lag "SELECT count(*) FROM sift_internal.maint_queue()
	WHERE relation IN ('items_pa1'::regclass, 'items_pa2'::regclass, 'items_sc1'::regclass)
	  AND job = 'derived_refresh' AND phase = 'queued' AND next_run_at > clock_timestamp()")
diag "within 3s delay window: pa1_delta=$((pa1_r1 - pa1_r0)) sc1_delta=$((sc1_r1 - sc1_r0)) queued_wait=$queued_wait"
check "preagg does not bypass delay gate on steady DML + VACUUM" test "$((pa1_r1 - pa1_r0))" -eq 0
check "scope does not bypass delay gate on steady DML + VACUUM + read" test "$((sc1_r1 - sc1_r0))" -eq 0
check "all derived jobs wait on their delay timer (worker idle in between)" test "$queued_wait" -eq 3

# Wait for the 3s delay to expire and the single round to complete
round_done() {
	[[ $(sql lag "SELECT (SELECT runs FROM sift_internal.rel_observability('items_pa1'::regclass)) > $pa1_r0
		AND (SELECT runs FROM sift_internal.rel_observability('items_pa2'::regclass)) > $pa2_r0
		AND (SELECT runs FROM sift_internal.rel_observability('items_sc1'::regclass)) > $sc1_r0
		AND NOT EXISTS (SELECT FROM sift_internal.maint_queue()
			WHERE relation IN ('items_pa1'::regclass, 'items_pa2'::regclass, 'items_sc1'::regclass) AND job = 'derived_refresh')") == t ]]
}
wait_for round_done 15 || bail "async round did not complete"

pa1_r2=$(runs_of items_pa1)
sc1_r2=$(runs_of items_sc1)
diag "after 3s delay round: pa1_delta=$((pa1_r2 - pa1_r0)) sc1_delta=$((sc1_r2 - sc1_r0))"
diag "health after round: $(sql lag "SELECT relation || ': ' || detail FROM sift.health() WHERE check_name = 'derived_lag' ORDER BY relation")"
check "at most one derived round per delay window for preagg" test "$((pa1_r2 - pa1_r0))" -eq 1
check "at most one derived round per delay window for scope" test "$((sc1_r2 - sc1_r0))" -eq 1
check "health derived_lag clears for all indexes after async round" test "$(sql lag "SELECT count(*) FROM sift.health() WHERE check_name = 'derived_lag'")" -eq 0

finish
