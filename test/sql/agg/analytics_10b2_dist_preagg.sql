-- Track 10B-2: COUNT(DISTINCT entity_id) in map_preagg & two_preagg (DIST_SRC_DIM,
-- DIST_SRC_ZONE_CONST, DIST_SRC_LIST), has_bin && is_list via sift_pag_fact_bins,
-- parallel map_preagg guards + even/odd SAGG_COUNT_ROWS tags, NULL entity_ids,
-- multi-entity granules, and overlapping same-label periods in two_preagg.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE FUNCTION d10b2_check(label text, q text, par_workers int)
RETURNS TABLE(test_name text, parity_ok bool, map_hit bool, two_hit bool)
LANGUAGE plpgsql AS $$
DECLARE
	l text;
	n_preagg int := 0;
	n_two int := 0;
	sift_ans text;
	pg_ans text;
BEGIN
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);
	PERFORM set_config('max_parallel_workers_per_gather', par_workers::text, true);
	IF par_workers > 0 THEN
		PERFORM set_config('parallel_setup_cost', '0', true);
		PERFORM set_config('parallel_tuple_cost', '0', true);
		PERFORM set_config('min_parallel_table_scan_size', '0', true);
		PERFORM set_config('min_parallel_index_scan_size', '0', true);
	ELSE
		PERFORM set_config('parallel_setup_cost', '1000', true);
		PERFORM set_config('parallel_tuple_cost', '0.1', true);
	END IF;

	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) ' || q LOOP
		n_preagg := n_preagg + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0);
		n_two := n_two + coalesce(substring(l from 'Pre-Aggregated Granules:\s*(\d+)')::int, 0);
	END LOOP;

	EXECUTE 'SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO sift_ans;

	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	PERFORM set_config('sift.enable_scan', 'off', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.enable_col_scan', 'off', true);
	EXECUTE 'SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO pg_ans;

	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);

	IF sift_ans IS DISTINCT FROM pg_ans THEN
		RAISE EXCEPTION '% parity mismatch:\nsift=%\npg=%', label, sift_ans, pg_ans;
	END IF;

	RETURN QUERY SELECT label, true, n_preagg > 0, n_two > 0;
END $$;

-- 12,288 rows (~3+ granules): single-entity granules (1, 2) + >64 mixed-entity granules (101..300)
CREATE TABLE facts_10b2 (
	id bigint PRIMARY KEY,
	entity_id bigint NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamptz,
	doc jsonb NOT NULL,
	items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_10b2
SELECT
	g,
	CASE
		WHEN g <= 4096 THEN 1
		WHEN g <= 8192 THEN 2
		ELSE 101 + ((g - 8193) % 200)
	END,
	CASE
		WHEN g <= 4096 THEN DATE '2025-01-01' + (((g - 1) * 180) / 4096)
		WHEN g <= 8192 THEN DATE '2024-01-01' + (((g - 4097) * 180) / 4096)
		ELSE DATE '2024-01-01' + ((g - 8193) % 540)
	END,
	CASE WHEN g > 4096 AND g <= 8192 AND g % 128 = 0 THEN TIMESTAMPTZ '2025-06-15 00:00:00Z' ELSE NULL END,
	format('{"overall":%s,"overall_sub":%s,"metric1":%s}',
		round((4.0 + (g % 61) * 0.1)::numeric, 1),
		round((3.5 + ((g * 3) % 65) * 0.1)::numeric, 1),
		round((4.0 + ((g * 5) % 61) * 0.1)::numeric, 1))::jsonb,
	format(
		'{"entries":[{"cat":"%s","score":%s},{"cat":"%s","score":%s}]}',
		(ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + (g % 4)],
		round((4.0 + (g % 61) * 0.1)::numeric, 1),
		(ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + ((g + 1) % 4)],
		round((4.5 + ((g * 3) % 55) * 0.1)::numeric, 1)
	)::jsonb
FROM generate_series(1, 12288) g;

-- Non-bucketed table with single-entity granules
CREATE TABLE facts_nobucket_10b2 (
	id bigint PRIMARY KEY,
	entity_id bigint NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamptz,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_nobucket_10b2
SELECT id, entity_id, event_date, deleted_at, doc FROM facts_10b2 WHERE id <= 4096;

-- Table exercising DIST_SRC_DIM (entity_id as SIFT_PDIM_INT64 cube dim) + NULL entity_ids:
--   1..4096:     entity_id = 1
--   4097..8192:  mixed NULLs + entities 10..89 (>64 entities/granule, with NULLs)
--   8193..12288: all NULL entity_ids
CREATE TABLE facts_null_10b2 (
	id bigint PRIMARY KEY,
	entity_id bigint,
	event_date date NOT NULL,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_null_10b2
SELECT
	g,
	CASE
		WHEN g <= 4096 THEN 1
		WHEN g <= 8192 THEN CASE WHEN g % 7 = 0 THEN NULL ELSE 10 + ((g - 4097) % 80) END
		ELSE NULL
	END,
	DATE '2025-01-01' + (g % 30),
	format('{"overall":%s,"metric1":%s}',
		round((4.0 + (g % 61) * 0.1)::numeric, 1),
		round((4.0 + ((g * 5) % 61) * 0.1)::numeric, 1))::jsonb
FROM generate_series(1, 12288) g;

-- Separate non-bucketed NULL table (no entity_id cube dim) to test DIST_SRC_ZONE_CONST on all-NULL + mixed-NULL granules
CREATE TABLE facts_null_zc_10b2 (
	id bigint PRIMARY KEY,
	entity_id bigint,
	event_date date NOT NULL,
	doc jsonb NOT NULL,
	items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_null_zc_10b2
SELECT
	g,
	CASE
		WHEN g <= 4096 THEN 1
		WHEN g <= 8192 THEN NULL
		ELSE CASE WHEN g % 5 = 0 THEN NULL ELSE 2 END
	END,
	DATE '2025-01-01' + (g % 30),
	format('{"overall":%s,"metric1":%s}',
		round((4.0 + (g % 61) * 0.1)::numeric, 1),
		round((4.0 + ((g * 5) % 61) * 0.1)::numeric, 1))::jsonb,
	format('{"entries":[{"cat":"%s","score":%s}]}',
		(ARRAY['cat_a', 'cat_b'])[1 + (g % 2)],
		round((4.0 + (g % 61) * 0.1)::numeric, 1))::jsonb
FROM generate_series(1, 12288) g;

VACUUM (FREEZE, ANALYZE) facts_10b2, facts_nobucket_10b2, facts_null_10b2, facts_null_zc_10b2;

CREATE INDEX facts_10b2_col ON facts_10b2 USING sift_col (
	id, entity_id, event_date, deleted_at, doc, items
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8, items.entries[]{cat astext, score float8}',
	buckets = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]'
);

CREATE INDEX facts_nobucket_10b2_col ON facts_nobucket_10b2 USING sift_col (
	id, entity_id, event_date, deleted_at, doc
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8',
	preagg = 'rollup(doc.*)'
);

CREATE INDEX facts_null_10b2_col ON facts_null_10b2 USING sift_col (
	id, entity_id, event_date, doc
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8',
	buckets = 'doc.*: [6.0, 8.0]',
	preagg = 'cube(entity_id)'
);

CREATE INDEX facts_null_zc_10b2_col ON facts_null_zc_10b2 USING sift_col (
	id, entity_id, event_date, doc, items
) WITH (
	key_order = 'id',
	paths = 'doc.* float8, items.entries[]{cat astext, score float8}',
	buckets = 'items.entries[].score: [6.0, 8.0]',
	preagg = 'cube(event_date); rollup(doc.*)'
);

-- P2a: map_preagg COUNT(DISTINCT entity_id) with >64 entities/granule (single-entity granules hit preagg, >64 mixed fallback cleanly)
SELECT * FROM d10b2_check('P2a_map_dist_entity_ovf',
	$$SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows,
	         count(DISTINCT f.entity_id) AS n_ent,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 < 6.0) AS n_lo
	  FROM facts_10b2 f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY 1, 2$$, 0);

-- P2a_par: parallel map_preagg with COUNT(DISTINCT f.id) (even/odd tag) + COUNT(DISTINCT f.entity_id)
SELECT * FROM d10b2_check('P2a_par_map_dist_rows',
	$$SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows,
	         count(DISTINCT f.entity_id) AS n_ent,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi
	  FROM facts_10b2 f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY 1, 2$$, 2);

-- P2b: two_preagg COUNT(DISTINCT entity_id) + FILTER (WHERE avg_score >= 8.0) on list cube (has_bin && pb->is_list)
SELECT * FROM d10b2_check('P2b_two_dist_entity_filter',
	$$SELECT cat, round(avg(avg_score)::numeric, 6) AS avg_s, count(DISTINCT id) AS n_rows,
	         count(DISTINCT entity_id) AS n_ent,
	         count(DISTINCT entity_id) FILTER (WHERE avg_score >= 8.0) AS n_ent_hi,
	         count(DISTINCT entity_id) FILTER (WHERE avg_score < 6.0) AS n_ent_lo
	  FROM (
	    SELECT f.id, f.entity_id, e.cat, avg(e.score) AS avg_score
	    FROM facts_10b2 f
	    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
	    WHERE f.deleted_at IS NULL
	    GROUP BY f.id, f.entity_id, e.cat
	  ) t
	  GROUP BY cat$$, 0);

-- P2c: non-bucketed map_preagg COUNT(DISTINCT entity_id) via DIST_SRC_ZONE_CONST
SELECT * FROM d10b2_check('P2c_map_dist_entity_nobucket',
	$$SELECT r.key, round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows, count(DISTINCT f.entity_id) AS n_ent
	  FROM facts_nobucket_10b2 f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY r.key$$, 0);

-- DIST_SRC_DIM with >64 entities/granule AND NULL entity_ids + FILTER
SELECT * FROM d10b2_check('P2d_map_dist_dim_nulls',
	$$SELECT r.key,
	         count(*) AS n_elems,
	         count(DISTINCT f.id) AS n_rows,
	         count(DISTINCT f.entity_id) AS n_ent,
	         count(DISTINCT f.entity_id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_ent_hi
	  FROM facts_null_10b2 f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  GROUP BY r.key$$, 0);

-- DIST_SRC_ZONE_CONST with all-NULL granule + mixed-NULL granule (map_preagg and two_preagg)
SELECT * FROM d10b2_check('P2e_map_dist_zone_nulls',
	$$SELECT r.key, count(*) AS n_elems, count(DISTINCT f.entity_id) AS n_ent
	  FROM facts_null_zc_10b2 f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  GROUP BY r.key$$, 0);

SELECT * FROM d10b2_check('P2f_two_dist_zone_nulls_filter',
	$$SELECT cat, count(*) AS n_facts,
	         count(DISTINCT entity_id) AS n_ent,
	         count(DISTINCT entity_id) FILTER (WHERE avg_score >= 8.0) AS n_ent_hi
	  FROM (
	    SELECT f.id, f.entity_id, e.cat, avg(e.score) AS avg_score
	    FROM facts_null_zc_10b2 f
	    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
	    GROUP BY f.id, f.entity_id, e.cat
	  ) t
	  GROUP BY cat$$, 0);

-- Overlapping same-label periods in two_preagg without rewrite_dist_id (distinct_pay = true)
SELECT * FROM d10b2_check('P2g_two_dup_period_overlap',
	$$WITH periods(p, rng) AS (
	    VALUES ('dup', daterange('2025-01-01', '2025-03-31', '[]')),
	           ('dup', daterange('2025-01-01', '2025-07-01', '[)'))
	  ),
	  per_fact AS (
	    SELECT f.id, periods.p, e.cat, avg(e.score) AS avg_score
	    FROM facts_10b2 f
	    JOIN periods ON f.event_date <@ periods.rng
	    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
	    WHERE f.entity_id = 1
	    GROUP BY 1, 2, 3
	  )
	  SELECT cat, p, round(avg(avg_score)::numeric, 6) AS avg_s, count(*) AS n_facts
	  FROM per_fact
	  GROUP BY cat, p$$, 0);

-- GROUPING SETS / ROLLUP with COUNT(DISTINCT f.id): SAGG_COUNT_ROWS must not double-count across map keys
SELECT * FROM d10b2_check('P2h_map_grouping_sets_count_rows',
	$$SELECT r.key, count(DISTINCT f.id) AS n_rows
	  FROM facts_10b2 f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY GROUPING SETS ((r.key), ())$$, 0);

SELECT * FROM d10b2_check('P2i_map_rollup_count_rows',
	$$SELECT r.key, count(DISTINCT f.id) AS n_rows
	  FROM facts_10b2 f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY ROLLUP (r.key)$$, 0);

DROP TABLE facts_null_zc_10b2, facts_null_10b2, facts_nobucket_10b2, facts_10b2;
DROP FUNCTION d10b2_check(text, text, int);
