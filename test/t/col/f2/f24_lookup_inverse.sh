#!/usr/bin/env bash
# Format 2.4 shared reverse dependency postings + lookup-independent intermediate cubes:
#   1. 1,024 granules across 16 base parts; a changed lookup key lives in exactly 3 granules
#      => base_granules_decoded <= 3, dep_postings_decoded > 0, logical_slices_changed = 3,
#         Format 2.4 capability bit 42 set, exact EXCEPT ALL parity, sift.check = 0.
#   2. High-fanout lookup mapping change across an additive lookup-independent intermediate cube
#      => base_granules_decoded = 0, intermediate_cube_remaps > 0, exact EXCEPT ALL parity,
#         sift.check = 0.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 13
node_init f24li 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
maintenance_work_mem = '64MB'"
node_start f24li || bail "start failed"

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock f24li)" -p "$(port f24li)" -U postgres -d "$(node_db f24li)" "$@"
}

sql f24li "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# Fixture: 1,024 granules (16 rows/granule = 16,384 rows) across 16 daily parts (64 granules/part).
# Granules 0..1023 each have a distinct raw_k1 = 'k_g' || g EXCEPT granules 7, 333, 912
# which share target key 'k_target', plus every granule also has high-fanout key 'k_hot'.
psql_fresh <<'SQL' >/dev/null || bail "fixture setup failed"
SET TimeZone = 'UTC';
SET jit = off;
SET sift.test_limits = 'f2_granule_rows=16';

CREATE TABLE dim_entities (
	entity_id int PRIMARY KEY,
	etype text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE dim_mappings (
	id int PRIMARY KEY,
	etype text NOT NULL,
	raw_k1 text NOT NULL,
	raw_k2 text NOT NULL,
	mapped_k1 text,
	mapped_k2 text
) WITH (autovacuum_enabled = false);

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX dim_entities_j ON dim_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX dim_mappings_j ON dim_mappings USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_mappings_key ON dim_mappings (etype, raw_k1, raw_k2);

INSERT INTO dim_entities SELECT g, 't0' FROM generate_series(1, 16) g;

INSERT INTO dim_mappings (id, etype, raw_k1, raw_k2, mapped_k1, mapped_k2)
SELECT g + 1, 't0', 'k_g' || g, 's0', 'out_g' || (g % 32), 'sub_' || (g % 8)
FROM generate_series(0, 1023) g;
INSERT INTO dim_mappings VALUES
	(2001, 't0', 'k_target', 's0', 'out_target_v1', 'sub_target_v1'),
	(2002, 't0', 'k_hot', 's0', 'out_hot_v1', 'sub_hot_v1');

INSERT INTO facts (id, entity_id, event_date, doc)
SELECT
	i,
	1 + ((i - 1) / 1024),
	DATE '2025-01-01' + ((i - 1) / 1024),
	jsonb_build_object('items', jsonb_build_array(
		jsonb_build_object(
			'raw_k1', CASE WHEN ((i - 1) / 16) IN (7, 333, 912) THEN 'k_target' ELSE 'k_g' || ((i - 1) / 16) END,
			'raw_k2', 's0',
			'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
			'score', ((i % 5) + 1)::float8
		),
		jsonb_build_object(
			'raw_k1', 'k_hot',
			'raw_k2', 's0',
			'pol', 'pos',
			'score', ((i % 7) + 1)::float8
		)
	))
FROM generate_series(1, 16384) i;

VACUUM (FREEZE, ANALYZE) dim_entities, dim_mappings, facts;

CREATE INDEX facts_col ON facts USING sift_col (event_date, entity_id, id, doc)
WITH (key_order = 'entity_id, event_date',
      time_slice = '1 day',
      paths = 'doc.items[]{raw_k1 astext, raw_k2 astext, pol astext, score float8}',
      preagg = 'off',
      track_changes = 'ctid');

-- Index 1: per_fact lookup preagg under default 2.3 (exercises reverse postings -> <= 3 granule decodes)
CREATE INDEX facts_pa_pf ON facts USING sift_preagg (entity_id)
WITH (unnest = 'doc.items', dims = 'mapped_k1, mapped_k2',
      measures = 'avg(score), count(score), per_fact',
      element_enum = 'pol', granularity = 'granule', refresh = 'manual',
      list_lookup = 'entity_id -> dim_entities(entity_id, etype) | dim_mappings(etype, raw_k1=raw_k1, raw_k2=raw_k2) -> (mapped_k1, mapped_k2)');

-- Index 2: Format 2.4 lookup-independent intermediate cube (0 base granule decodes on high-fanout mapping change)
SET sift.format_version = '2.4';
CREATE INDEX facts_pa_add ON facts USING sift_preagg (entity_id)
WITH (unnest = 'doc.items', dims = 'mapped_k1, mapped_k2',
      measures = 'avg(score), count(score), sum(score)',
      granularity = 'granule', refresh = 'manual',
      list_lookup = 'entity_id -> dim_entities(entity_id, etype) | dim_mappings(etype, raw_k1=raw_k1, raw_k2=raw_k2) -> (mapped_k1, mapped_k2)');
RESET sift.format_version;
SQL

check "fixture has 1024 base granules" \
	test "$(psql_fresh -c "SELECT sum(granules) FROM sift.parts('facts_col') WHERE kind = 'immutable'")" = "1024"

check "Format 2.4 capability bit 42 set on facts_pa_pf" \
	test "$(psql_fresh -c "SELECT format_minor >= 4 AND (compat_flags & (1::bigint << 42)) <> 0 FROM sift._test_f2_meta_caps('facts_pa_pf')")" = "t"

check "Format 2.4 capability bit 42 set on facts_pa_add" \
	test "$(psql_fresh -c "SELECT format_minor >= 4 AND (compat_flags & (1::bigint << 42)) <> 0 FROM sift._test_f2_meta_caps('facts_pa_add')")" = "t"

verify_parity() {
	local label=$1 diff_cnt
	diff_cnt=$(psql_fresh <<'SQL'
SET TimeZone = 'UTC';
SET jit = off;
SET sift.enable_agg = on;

CREATE TEMP TABLE got_pf AS
WITH items AS NOT MATERIALIZED (
	SELECT f.id, f.entity_id, lm.mapped_k1 AS k1, lm.mapped_k2 AS k2, it.score
	FROM facts f
	JOIN dim_entities e ON e.entity_id = f.entity_id
	JOIN LATERAL (
		SELECT raw_k1, raw_k2, score
		FROM jsonb_to_recordset(f.doc -> 'items') AS it(raw_k1 text, raw_k2 text, pol text, score float8)
		WHERE it.score IS NOT NULL
	) it ON true
	LEFT JOIN LATERAL (
		SELECT mapped_k1, mapped_k2 FROM dim_mappings
		WHERE dim_mappings.etype = e.etype AND dim_mappings.raw_k1 = it.raw_k1 AND dim_mappings.raw_k2 = it.raw_k2
		LIMIT 1
	) lm ON true
	WHERE lm.mapped_k1 IS NOT NULL
)
SELECT a.entity_id, a.k1, a.k2, round(avg(a.score)::numeric, 6) AS avg_score, count(DISTINCT a.id) AS total_n
FROM (SELECT id, entity_id, k1, k2, avg(score) AS score FROM items GROUP BY id, entity_id, k1, k2) a
GROUP BY 1, 2, 3;

CREATE TEMP TABLE got_add AS
SELECT f.entity_id, lm.mapped_k1 AS k1, lm.mapped_k2 AS k2,
       count(it.score) AS cnt, round(sum(it.score)::numeric, 6) AS sm
FROM facts f
JOIN dim_entities e ON e.entity_id = f.entity_id
JOIN LATERAL (
	SELECT raw_k1, raw_k2, score
	FROM jsonb_to_recordset(f.doc -> 'items') AS it(raw_k1 text, raw_k2 text, pol text, score float8)
	WHERE it.score IS NOT NULL
) it ON true
LEFT JOIN LATERAL (
	SELECT mapped_k1, mapped_k2 FROM dim_mappings
	WHERE dim_mappings.etype = e.etype AND dim_mappings.raw_k1 = it.raw_k1 AND dim_mappings.raw_k2 = it.raw_k2
	LIMIT 1
) lm ON true
WHERE lm.mapped_k1 IS NOT NULL
GROUP BY 1, 2, 3;

SET sift.enable_agg = off;

CREATE TEMP TABLE exp_pf AS
WITH items AS NOT MATERIALIZED (
	SELECT f.id, f.entity_id, lm.mapped_k1 AS k1, lm.mapped_k2 AS k2, it.score
	FROM facts f
	JOIN dim_entities e ON e.entity_id = f.entity_id
	JOIN LATERAL (
		SELECT raw_k1, raw_k2, score
		FROM jsonb_to_recordset(f.doc -> 'items') AS it(raw_k1 text, raw_k2 text, pol text, score float8)
		WHERE it.score IS NOT NULL
	) it ON true
	LEFT JOIN LATERAL (
		SELECT mapped_k1, mapped_k2 FROM dim_mappings
		WHERE dim_mappings.etype = e.etype AND dim_mappings.raw_k1 = it.raw_k1 AND dim_mappings.raw_k2 = it.raw_k2
		LIMIT 1
	) lm ON true
	WHERE lm.mapped_k1 IS NOT NULL
)
SELECT a.entity_id, a.k1, a.k2, round(avg(a.score)::numeric, 6) AS avg_score, count(DISTINCT a.id) AS total_n
FROM (SELECT id, entity_id, k1, k2, avg(score) AS score FROM items GROUP BY id, entity_id, k1, k2) a
GROUP BY 1, 2, 3;

CREATE TEMP TABLE exp_add AS
SELECT f.entity_id, lm.mapped_k1 AS k1, lm.mapped_k2 AS k2,
       count(it.score) AS cnt, round(sum(it.score)::numeric, 6) AS sm
FROM facts f
JOIN dim_entities e ON e.entity_id = f.entity_id
JOIN LATERAL (
	SELECT raw_k1, raw_k2, score
	FROM jsonb_to_recordset(f.doc -> 'items') AS it(raw_k1 text, raw_k2 text, pol text, score float8)
	WHERE it.score IS NOT NULL
) it ON true
LEFT JOIN LATERAL (
	SELECT mapped_k1, mapped_k2 FROM dim_mappings
	WHERE dim_mappings.etype = e.etype AND dim_mappings.raw_k1 = it.raw_k1 AND dim_mappings.raw_k2 = it.raw_k2
	LIMIT 1
) lm ON true
WHERE lm.mapped_k1 IS NOT NULL
GROUP BY 1, 2, 3;

SELECT
	(SELECT count(*) FROM (SELECT * FROM got_pf EXCEPT ALL SELECT * FROM exp_pf) d1) +
	(SELECT count(*) FROM (SELECT * FROM exp_pf EXCEPT ALL SELECT * FROM got_pf) d2) +
	(SELECT count(*) FROM (SELECT * FROM got_add EXCEPT ALL SELECT * FROM exp_add) d3) +
	(SELECT count(*) FROM (SELECT * FROM exp_add EXCEPT ALL SELECT * FROM got_add) d4);
SQL
	)
	check "$label: exact bidirectional EXCEPT ALL parity (diffs=${diff_cnt:-err})" test "$diff_cnt" = "0"
}

verify_parity "initial"

# Case 1: Edit k_target (present in exactly 3 of 1,024 granules: 7, 333, 912).
stats_pf=$(psql_fresh <<'SQL'
UPDATE dim_mappings SET mapped_k1 = 'out_target_v2', mapped_k2 = 'sub_target_v2' WHERE id = 2001;
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('facts_pa_pf') \g /dev/null
SELECT base_granules_decoded || '|' || dep_postings_decoded || '|' || logical_slices_changed
FROM sift._test_f2_preagg_refresh_stats(true);
SQL
)
IFS='|' read -r dec_pf post_pf chg_pf <<< "$stats_pf"
diag "Case 1 (k_target in 3/1024 granules): decoded=$dec_pf dep_postings_decoded=$post_pf logical_slices_changed=$chg_pf"
check "Case 1: <= 3 base granule decodes out of 1,024 (got $dec_pf)" test "$dec_pf" -le 3
check "Case 1: dep_postings_decoded > 0 (got $post_pf)" test "$post_pf" -gt 0
check "Case 1: logical_slices_changed > 0 (got $chg_pf)" test "$chg_pf" -gt 0

# Refresh facts_pa_add for k_target too, then test Case 2: high-fanout k_hot in ALL 1,024 granules!
stats_add=$(psql_fresh <<'SQL'
SELECT sift.maintain('facts_pa_add') \g /dev/null
UPDATE dim_mappings SET mapped_k1 = 'out_hot_v2', mapped_k2 = 'sub_hot_v2' WHERE id = 2002;
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('facts_pa_add') \g /dev/null
SELECT base_granules_decoded || '|' || dep_postings_decoded || '|' || intermediate_cube_remaps
FROM sift._test_f2_preagg_refresh_stats(true);
SQL
)
IFS='|' read -r dec_add post_add remaps_add <<< "$stats_add"
diag "Case 2 (high-fanout k_hot across 1,024 granules): decoded=$dec_add dep_postings_decoded=$post_add remaps=$remaps_add"
check "Case 2: 0 base granule decodes via intermediate cube remap (got $dec_add)" test "$dec_add" = "0"
check "Case 2: intermediate_cube_remaps = 1024 (got $remaps_add)" test "$remaps_add" = "1024"

# Catch up facts_pa_pf on k_hot so both indexes are current before final parity + sift.check
psql_fresh -c "SELECT sift.maintain('facts_pa_pf')" >/dev/null || bail "final maintain failed"
verify_parity "after_updates"

check "sift.check('facts_pa_pf', true) = 0" \
	test "$(psql_fresh -c "SELECT count(*) FROM sift.check('facts_pa_pf', true)")" = "0"
check "sift.check('facts_pa_add', true) = 0" \
	test "$(psql_fresh -c "SELECT count(*) FROM sift.check('facts_pa_add', true)")" = "0"
check "sift.check('facts_col', true) = 0" \
	test "$(psql_fresh -c "SELECT count(*) FROM sift.check('facts_col', true)")" = "0"

finish
