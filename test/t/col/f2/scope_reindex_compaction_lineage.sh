#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP needs Format 2 and pg_sift_test'; exit 0; fi

plan 10
node_init reindex_lin 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0"
node_start reindex_lin || bail "start failed"
D=$(dir reindex_lin)

sql reindex_lin <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE groups_map (entity_id int, group_id int, PRIMARY KEY (entity_id, group_id));
INSERT INTO groups_map SELECT i, i % 2 FROM generate_series(1, 128) i;
CREATE TABLE facts (id int, entity_id int, event_date date, kind int, amount int);
INSERT INTO facts SELECT i, (i % 128) + 1, date '2025-01-01' + (i % 30), i % 4, (i % 97) + 1
FROM generate_series(1, 512) i;
VACUUM (FREEZE, ANALYZE) facts, groups_map;
SET sift.test_limits = 'f2_granule_rows=64';
CREATE INDEX facts_base ON facts USING sift_col (id, entity_id, event_date, kind, amount)
	WITH (key_order = 'id', track_changes = 'ctid');
INSERT INTO facts SELECT i, (i % 128) + 1, date '2025-02-01' + (i % 28), i % 4, (i % 89) + 1
FROM generate_series(513, 1024) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab;
WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 0)
SELECT done FROM p, sift._test_f2_compact('facts_base', 1, NULL, p.ids);
VACUUM (FREEZE) facts;
CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, event_date)
	WITH (base = 'facts_base', pairs = 'groups_map(entity_id, group_id)', dims = 'kind', measures = 'amount', refresh = 'manual');
SQL

at_gate() {
	[[ $(sql reindex_lin "SELECT count(*) FROM pg_locks
		WHERE locktype = 'advisory' AND classid = 20983 AND objid = $1 AND NOT granted") == 1 ]]
}

query="SELECT kind, count(*), sum(amount) FROM facts JOIN groups_map USING (entity_id) WHERE group_id = 1 GROUP BY kind"
answer() { sql reindex_lin "SET sift.agg_force = on" "$query ORDER BY kind"; }
native() { sql reindex_lin "SET sift.enable_agg = off" "$query ORDER BY kind"; }

# Case 1: REINDEX INDEX CONCURRENTLY facts_scope + mid-build pure compaction [P1, P2] -> Pnew.
tap_tx_hold reindex_lin publish "SELECT pg_advisory_lock(20983, 8)"
sess_open reindex_lin reidx
sess_say reidx "\set ON_ERROR_STOP on"
sess_say reidx "SET sift.test_build_gate = on; REINDEX INDEX CONCURRENTLY facts_scope; SELECT 'reindexed';"
wait_for 'at_gate 8' 20 || bail "reindex gate 8: $(tail -15 "$D/reidx.out")"

compacted=$(sql reindex_lin "WITH gens AS (SELECT array_agg(part_gen ORDER BY part_gen) AS ids
	FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level > 0)
	SELECT done FROM gens, sift._test_f2_compact('facts_base', 1, NULL, gens.ids)")
check "mid-build pure compaction committed" test "$compacted" = "t"

tap_tx_release publish
wait_for "grep -qx reindexed '$D/reidx.out'" 20 || bail "reindex failed: $(tail -15 "$D/reidx.out")"
sess_close reidx || bail "reindex session failed"

# Immediately after REINDEX flips valid (no maintain call): must serve Stored summary!
plan_text=$(sql reindex_lin "SET sift.agg_force = on" "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF) $query")
diag "$(grep -E 'Scope Source|Summary Coverage|Scope Fallback' <<<"$plan_text" || true)"
check "pure mid-build compaction: query immediately serves Stored summary" grep -q 'Scope Source: Stored summary' <<<"$plan_text"
check "pure mid-build compaction: query matches native SQL" test "$(answer)" = "$(native)"
check "pure mid-build compaction: sift.check clean" test -z "$(sql reindex_lin "SELECT * FROM sift.check('facts_scope')")"

# Verify base manifest version is synced (no Summary Coverage fallback or bridge needed).
check "pure mid-build compaction: summary coverage is clean" grep -q 'Summary Coverage: Current' <<<"$plan_text"

# Case 2: REINDEX INDEX CONCURRENTLY facts_scope + mid-build compaction with folded deletes.
sql reindex_lin <<'SQL' >/dev/null || bail "case 2 setup failed"
DELETE FROM facts WHERE id % 2 = 0;
SET sift.dead_rewrite_pct = 99;
VACUUM facts;
RESET sift.dead_rewrite_pct;
SQL

tap_tx_hold reindex_lin publish2 "SELECT pg_advisory_lock(20983, 8)"
sess_open reindex_lin reidx2
sess_say reidx2 "\set ON_ERROR_STOP on"
sess_say reidx2 "SET sift.test_build_gate = on; REINDEX INDEX CONCURRENTLY facts_scope; SELECT 'reindexed2';"
wait_for 'at_gate 8' 20 || bail "reindex2 gate 8: $(tail -15 "$D/reidx2.out")"

compacted2=$(sql reindex_lin "WITH gens AS (SELECT array_agg(part_gen ORDER BY part_gen) AS ids
	FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level > 0)
	SELECT done || ':' || dead_dropped FROM gens, sift._test_f2_compact('facts_base', 1, NULL, gens.ids)")
diag "compacted2=$compacted2"
check "mid-build delete-folding compaction committed" test "${compacted2%%:*}" = "true" -a "${compacted2#*:}" -gt 0

tap_tx_release publish2
wait_for "grep -qx reindexed2 '$D/reidx2.out'" 20 || bail "reindex2 failed: $(tail -15 "$D/reidx2.out")"
sess_close reidx2 || bail "reindex2 session failed"

plan_text2=$(sql reindex_lin "SET sift.agg_force = on" "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF) $query")
diag "$(grep -E 'Scope Source|Summary Coverage|Scope Fallback' <<<"$plan_text2" || true)"
check "folded-delete mid-build compaction: query immediately serves Stored summary" grep -q 'Scope Source: Stored summary' <<<"$plan_text2"
check "folded-delete mid-build compaction: query matches native SQL" test "$(answer)" = "$(native)"
check "folded-delete mid-build compaction: sift.check clean" test -z "$(sql reindex_lin "SELECT * FROM sift.check('facts_scope')")"
check "folded-delete mid-build compaction: summary coverage is clean" grep -q 'Summary Coverage: Current' <<<"$plan_text2"

finish
