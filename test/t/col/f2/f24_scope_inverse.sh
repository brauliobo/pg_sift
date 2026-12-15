#!/usr/bin/env bash
# Format 2.4 shared reverse dependency postings for sift_scope:
#   - Multi-partition facts + 2-hop pairs + duplicate direct/indirect pairs
#   - Verifies Format 2.4 capability bit 42, dep_postings_decoded > 0,
#     logical_slices_changed > 0, exact bidirectional EXCEPT ALL parity,
#     and sift.check = 0 across direct, duplicate-pair, and 2-hop edits.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 11
node_init f24si 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
maintenance_work_mem = '32MB'"
node_start f24si || bail "start failed"

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock f24si)" -p "$(port f24si)" -U postgres -d "$(node_db f24si)" "$@"
}

sql f24si "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

psql_fresh <<'SQL' >/dev/null || bail "fixture setup failed"
SET TimeZone = 'UTC';
SET jit = off;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE dim_pairs (
	id serial PRIMARY KEY,
	member_id int,
	group_id int,
	scope_key int NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE dim_entities (
	id serial PRIMARY KEY,
	group_id int NOT NULL,
	member_id int NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX dim_pairs_direct ON dim_pairs (scope_key, member_id) WHERE member_id IS NOT NULL;
CREATE INDEX dim_pairs_group ON dim_pairs (scope_key, group_id) WHERE group_id IS NOT NULL;
CREATE INDEX dim_entities_grp ON dim_entities (group_id, member_id);

-- Direct pairs for members 1..160 -> scope_key 1..8 (including intentional duplicate pairs for member 1..10)
INSERT INTO dim_pairs (member_id, scope_key)
SELECT m, ((m - 1) / 20) + 1 FROM generate_series(1, 160) m;
INSERT INTO dim_pairs (member_id, scope_key)
SELECT m, 1 FROM generate_series(1, 10) m;

-- 2-hop group pairs: groups 1..8 -> scope_key 1..8; members 1..160 assigned to groups (creates direct+2-hop overlaps!)
INSERT INTO dim_pairs (group_id, scope_key)
SELECT g, g FROM generate_series(1, 8) g;
INSERT INTO dim_entities (group_id, member_id)
SELECT ((m - 1) / 20) + 1, m FROM generate_series(1, 160) m;

CREATE TABLE facts (
	id int NOT NULL,
	member_id int NOT NULL,
	event_day date NOT NULL,
	kind int NOT NULL,
	metric int NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX facts_base ON facts
	USING sift_col (id, member_id, event_day, kind, metric)
	WITH (key_order = 'member_id, event_day', preagg = 'off', track_changes = 'ctid');

SELECT sift._test_f2_split_many('facts_base', 1, NULL, 3, 40);

INSERT INTO facts
SELECT i, 1 + ((i - 1) % 160), date '2025-01-01' + ((i * 5) % 60), i % 4, 10 + ((i * 13) % 200)
FROM generate_series(1, 8000) i;

SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab;

SELECT bool_and(c.done)
FROM sift._test_f2_partitions('facts_base') part
CROSS JOIN LATERAL (
	SELECT array_agg(p.part_gen ORDER BY p.part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', part.part_id, part.key_lo) p
) g
CROSS JOIN LATERAL sift._test_f2_compact('facts_base', part.part_id, part.key_lo, g.ids) c;

VACUUM (FREEZE, ANALYZE) dim_pairs, dim_entities;
ANALYZE facts;

CREATE INDEX facts_scope ON facts USING sift_scope (member_id, event_day)
WITH (base = 'facts_base',
      pairs = 'dim_pairs(member_id, scope_key) using dim_pairs_direct | dim_pairs(group_id, scope_key) using dim_pairs_group via dim_entities(group_id, member_id) using dim_entities_grp',
      dims = 'kind', measures = 'metric', refresh = 'manual');
SQL

check "Format 2.4 capability bit 42 set on facts_scope" \
	test "$(psql_fresh -c "SELECT format_minor >= 4 AND (compat_flags & (1::bigint << 42)) <> 0 FROM sift._test_f2_meta_caps('facts_scope')")" = "t"

verify_parity() {
	local label=$1 diff_cnt
	diff_cnt=$(psql_fresh <<'SQL'
SET TimeZone = 'UTC';
SET jit = off;
SET sift.agg_force = on;
SET sift.enable_agg = on;

CREATE TEMP TABLE got_s1 AS
SELECT f.kind, count(*) AS c, sum(f.metric) AS s, min(f.metric) AS mn, max(f.metric) AS mx
FROM facts f
WHERE f.member_id IN (
	SELECT member_id FROM dim_pairs WHERE scope_key = 1 AND member_id IS NOT NULL
	UNION
	SELECT e.member_id FROM dim_pairs p JOIN dim_entities e ON e.group_id = p.group_id WHERE p.scope_key = 1 AND p.group_id IS NOT NULL
)
GROUP BY f.kind;

CREATE TEMP TABLE got_s2 AS
SELECT f.kind, count(*) AS c, sum(f.metric) AS s, min(f.metric) AS mn, max(f.metric) AS mx
FROM facts f
WHERE f.member_id IN (
	SELECT member_id FROM dim_pairs WHERE scope_key = 2 AND member_id IS NOT NULL
	UNION
	SELECT e.member_id FROM dim_pairs p JOIN dim_entities e ON e.group_id = p.group_id WHERE p.scope_key = 2 AND p.group_id IS NOT NULL
)
GROUP BY f.kind;

SET sift.agg_force = off;
SET sift.enable_agg = off;
SET sift.enable_col_scan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;

CREATE TEMP TABLE exp_s1 AS
SELECT f.kind, count(*) AS c, sum(f.metric) AS s, min(f.metric) AS mn, max(f.metric) AS mx
FROM facts f
WHERE f.member_id IN (
	SELECT member_id FROM dim_pairs WHERE scope_key = 1 AND member_id IS NOT NULL
	UNION
	SELECT e.member_id FROM dim_pairs p JOIN dim_entities e ON e.group_id = p.group_id WHERE p.scope_key = 1 AND p.group_id IS NOT NULL
)
GROUP BY f.kind;

CREATE TEMP TABLE exp_s2 AS
SELECT f.kind, count(*) AS c, sum(f.metric) AS s, min(f.metric) AS mn, max(f.metric) AS mx
FROM facts f
WHERE f.member_id IN (
	SELECT member_id FROM dim_pairs WHERE scope_key = 2 AND member_id IS NOT NULL
	UNION
	SELECT e.member_id FROM dim_pairs p JOIN dim_entities e ON e.group_id = p.group_id WHERE p.scope_key = 2 AND p.group_id IS NOT NULL
)
GROUP BY f.kind;

SELECT
	(SELECT count(*) FROM (SELECT * FROM got_s1 EXCEPT ALL SELECT * FROM exp_s1) d1) +
	(SELECT count(*) FROM (SELECT * FROM exp_s1 EXCEPT ALL SELECT * FROM got_s1) d2) +
	(SELECT count(*) FROM (SELECT * FROM got_s2 EXCEPT ALL SELECT * FROM exp_s2) d3) +
	(SELECT count(*) FROM (SELECT * FROM exp_s2 EXCEPT ALL SELECT * FROM got_s2) d4);
SQL
	)
	check "$label: exact bidirectional EXCEPT ALL parity (diffs=${diff_cnt:-err})" test "$diff_cnt" = "0"
}

verify_parity "initial"

# 1. Remove one duplicate direct pair for member 5 -> scope 1 (member 5 still in scope 1 via duplicate + 2-hop!)
psql_fresh <<'SQL' >/dev/null || bail "dup pair delete failed"
DELETE FROM dim_pairs WHERE id = (SELECT max(id) FROM dim_pairs WHERE member_id = 5 AND scope_key = 1);
SELECT sift.maintain('facts_scope');
SQL
verify_parity "after_duplicate_pair_delete"

# 2. 2-hop edit: move member 25 from group 2 to group 1 (and update direct pair) -> uses RDEP postings!
stats_2hop=$(psql_fresh <<'SQL'
DELETE FROM dim_pairs WHERE member_id = 25 AND scope_key = 2;
UPDATE dim_entities SET group_id = 1 WHERE member_id = 25;
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('facts_scope') \g /dev/null
SELECT dep_postings_decoded || '|' || logical_slices_changed
FROM sift._test_f2_preagg_refresh_stats(true);
SQL
)
IFS='|' read -r post_2hop chg_2hop <<< "$stats_2hop"
diag "2-hop edit (member 25): dep_postings_decoded=$post_2hop logical_slices_changed=$chg_2hop"
check "2-hop edit decoded reverse postings (got $post_2hop)" test "$post_2hop" -gt 0
check "2-hop edit tracked changed logical slices (got $chg_2hop)" test "$chg_2hop" -gt 0
verify_parity "after_2hop_move"

# 3. 2-hop add: assign member 140 into group 2 (lives in partition 4 only).
stats_add=$(psql_fresh <<'SQL'
INSERT INTO dim_entities (group_id, member_id) VALUES (2, 140);
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('facts_scope') \g /dev/null
SELECT dep_postings_decoded || '|' || logical_slices_changed
FROM sift._test_f2_preagg_refresh_stats(true);
SQL
)
IFS='|' read -r post_add chg_add <<< "$stats_add"
diag "2-hop add (member 140): dep_postings_decoded=$post_add logical_slices_changed=$chg_add"
check "2-hop add decoded reverse postings (got $post_add)" test "$post_add" -gt 0
check "2-hop add tracked changed logical slices (got $chg_add)" test "$chg_add" -gt 0
verify_parity "after_2hop_add"

check "sift.check('facts_scope', true) = 0" \
	test "$(psql_fresh -c "SELECT count(*) FROM sift.check('facts_scope', true)")" = "0"
check "sift.check('facts_base', true) = 0" \
	test "$(psql_fresh -c "SELECT count(*) FROM sift.check('facts_base', true)")" = "0"

finish
