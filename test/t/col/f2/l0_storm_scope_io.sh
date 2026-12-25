#!/usr/bin/env bash
# One-row writes spread over the partitions of a Format 2.0 index leave each partition fewer level-0 parts than merge its own: once the index holds SIFT_COMPACT_L0_MAX of them
# together, sift.col_maintenance_due and sift.status name their compaction and a pass of it leaves fewer than that. A summary read of a key of ten members beside those parts and soft deletes
# pending in every partition (Summary Coverage: Corrected with changes) opens only the added parts its members' keys reach, asks only the granules it visits for their pending
# deletes, and answers as the join does.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

PARTS=8
plan 9
node_init l0s 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0"
node_start l0s || bail "start failed"
sql l0s "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE entity_groups (entity_id int NOT NULL, grp_id int NOT NULL, deleted_at timestamptz, PRIMARY KEY (entity_id, grp_id)) WITH (autovacuum_enabled = false)" \
	"INSERT INTO entity_groups SELECT e, 1 + e % 2400, NULL FROM generate_series(1, 24000) e" \
	"CREATE UNIQUE INDEX entity_groups_active ON entity_groups (grp_id, entity_id) WHERE deleted_at IS NULL" \
	"CREATE INDEX entity_groups_journal ON entity_groups USING sift_col (entity_id, grp_id) WITH (track_changes = 'ctid')" \
	"CREATE TABLE facts (id bigint PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, deleted_at timestamptz, val int) WITH (autovacuum_enabled = false)" \
	"CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, deleted_at, val)
	 WITH (key_order = 'entity_id, event_date', scope = 'grp_id: entity_id -> entity_groups(entity_id, grp_id) using entity_groups_active', track_changes = 'ctid')" \
	"SELECT sift._test_f2_split_many('facts_col', 1, NULL, $((PARTS - 1)), 24000 / $PARTS)" \
	"INSERT INTO facts SELECT i, (1 + (i::bigint * 7919) % 24000)::int, date '2026-01-01' + i % 300, NULL, i % 10 FROM generate_series(1, 800000) i" \
	"VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts" "VACUUM (FREEZE, ANALYZE) entity_groups" >/dev/null || bail "setup failed"

# compaction_pass: the steps of a worker's compaction of every partition until it is done (no merge of neighbouring partitions, which a VACUUM of the index adds)
compaction_pass() {
	local step
	for _ in $(seq 1 80); do
		step=$(sql l0s "SELECT sift._test_f2_compact_step('facts_col', 0, 1)") || return 1
		[[ $step == done ]] && return 0
	done
	return 1
}
flush_slabs="SELECT count(sift._test_f2_slab_flush('facts_col', part_id, key_lo)) FROM sift._test_f2_partitions('facts_col') WHERE has_slab"
l0="SELECT sum(l0_parts) || '|' || max(l0_parts) || '|' || count(*) FROM sift._test_f2_partitions('facts_col')"
compaction_pass && for _ in $(seq 1 80); do step=$(sql l0s "SET sift.test_limits = 'compact_l1_max=1'" "SELECT sift._test_f2_compact_step('facts_col', 0, 2)") || bail "L2 settling failed"; [[ $step == done ]] && break; done && sql l0s "SELECT sift._test_f2_scope_refresh('facts_col', true)" >/dev/null || bail "settling failed"

# the storm: five rounds of one row in each partition, each round's slabs flushed as a worker does after the first row of a slab
for r in 1 2 3 4 5; do
	sql l0s "INSERT INTO facts SELECT 2000000 + $r * 100 + g, g * (24000 / $PARTS) + 500 + $r, date '2026-04-01' + $r, NULL, 3 FROM generate_series(0, $((PARTS - 1))) g" \
		"$flush_slabs" >/dev/null || bail "storm round $r failed"
done
storm=$(sql l0s "$l0")
diag "level-0 parts after the storm (total|largest|partitions): $storm"
check "the storm leaves each partition under the level-0 count that merges its own, the index past SIFT_COMPACT_L0_MAX" \
	test "$(cut -d'|' -f2 <<<"$storm")" -lt 6 -a "$(cut -d'|' -f1 <<<"$storm")" -ge 24
due=$(sql l0s "SELECT coalesce(sift.col_maintenance_due('facts_col', false), 'none')")
diag "maintenance due: $due"
check "sift.col_maintenance_due names the compaction of the crowded level-0 parts" test "$due" != none
check "sift.status names the compaction of the crowded level-0 parts as due" test "$(sql l0s "SELECT maint_due FROM sift.status('facts_col')")" == l0_compact

# soft deletes pending in every partition, a row added for a member of key 18 and one of its rows deleted: the summary is read with the changes
for r in 1 2 3; do
	sql l0s "UPDATE facts SET deleted_at = now() WHERE id IN (SELECT 1 + (g * 104729 + $r * 7) % 800000 FROM generate_series(1, 80) g)" "$flush_slabs" >/dev/null || bail "soft deletes failed"
done
sql l0s "INSERT INTO facts VALUES (3000001, 2417, date '2026-05-01', NULL, 1)" "DELETE FROM facts WHERE id = (SELECT min(id) FROM facts WHERE entity_id = 4817)" "$flush_slabs" >/dev/null ||
	bail "member edits failed"

q="SELECT count(*), sum(val) FROM facts f JOIN entity_groups g USING (entity_id) WHERE g.deleted_at IS NULL AND f.deleted_at IS NULL
	AND f.event_date BETWEEN date '2026-01-01' AND date '2026-12-31' AND g.grp_id = 18"
read_q() {
	sql l0s "LOAD 'pg_sift'" "SELECT p #>> '{0,Plan,Custom Plan Provider}' || '|' || (p #>> '{0,Plan,Summary Coverage}') || '|' ||
		((p #>> '{0,Plan,Shared Hit Blocks}')::int + (p #>> '{0,Plan,Shared Read Blocks}')::int) || '|' ||
		coalesce(jsonb_path_query_first(p, '\$.**.\"Overlay Added Parts\"') #>> '{}', '-') || '|' || (p #>> '{0,Execution Time}')
	FROM (SELECT sift_explain_json(\$q\$EXPLAIN (ANALYZE, BUFFERS, SIFT, COSTS OFF, TIMING OFF, FORMAT JSON) $q\$q\$) p) x"
}
sql l0s "CREATE FUNCTION sift_explain_json(q text) RETURNS jsonb LANGUAGE plpgsql AS \$\$ DECLARE p jsonb; BEGIN EXECUTE q INTO p; RETURN p; END \$\$" >/dev/null ||
	bail "explain function failed"
out=$(read_q)
diag "summary read beside the storm (provider|coverage|buffers|added parts read|ms): $out"
check "a key of ten members is read from its summary with the changes" test "$(cut -d'|' -f1-2 <<<"$out")" == "Sift Scope Summary|Corrected with changes"
check "the read opens only the added parts whose keys reach a member: none of the storm's" test "$(cut -d'|' -f4 <<<"$out")" -le 30
check "the read stays within 250 buffers beside $(cut -d'|' -f1 <<<"$storm")+ tiny parts and soft deletes in every partition" test "$(cut -d'|' -f3 <<<"$out")" -le 250
check "the summary read answers as the join" test "$(sql l0s "$q")" == "$(sql l0s "SET sift.enable_agg = off" "SET sift.enable_col_scan = off" "$q")"

compaction_pass || bail "the compaction pass did not end"
after=$(sql l0s "$l0")
diag "level-0 parts after a compaction pass (total|largest|partitions): $after"
check "a compaction pass leaves the index under SIFT_COMPACT_L0_MAX level-0 parts" test "$(cut -d'|' -f1 <<<"$after")" -lt 24
check "the summary read answers as the join after the compaction" test "$(sql l0s "$q")" == "$(sql l0s "SET sift.enable_agg = off" "SET sift.enable_col_scan = off" "$q")"
finish
