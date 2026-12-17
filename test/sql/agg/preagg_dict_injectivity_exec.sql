-- Analytics R4 preagg execution: SAGG_COUNT_ROWS with per-part dictionary injectivity,
-- SIFT_PDIM_NULLFLAG (deleted_at IS [NOT] NULL) in map_preagg/two_preagg,
-- per-granule periods VALUES <@ range folding (including straddling granules, [) vs [],
-- empty/NULL ranges, and NULL dates), and Sift Scope Scan unnest once=true weight_capacity fix.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE FUNCTION r4_check(label text, q text, expect_mode text)
RETURNS TABLE(test_name text, parity_ok bool, preagg_hit bool) LANGUAGE plpgsql AS $$
DECLARE
	l text;
	n_preagg int := 0;
	n_two int := 0;
	has_scope_summary bool := false;
	sift_ans text;
	pg_ans text;
BEGIN
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) ' || q LOOP
		n_preagg := n_preagg + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0);
		n_two := n_two + coalesce(substring(l from 'Pre-Aggregated Granules:\s*(\d+)')::int, 0);
		has_scope_summary := has_scope_summary OR (l LIKE '%Scope Source: Stored summary%');
	END LOOP;
	EXECUTE 'SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO sift_ans;
	PERFORM set_config('sift.enable_scan', 'off', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.enable_col_scan', 'off', true);
	EXECUTE 'SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO pg_ans;
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);
	IF sift_ans IS DISTINCT FROM pg_ans THEN
		RAISE EXCEPTION '% parity mismatch: sift=% pg=%', label, sift_ans, pg_ans;
	END IF;
	RETURN QUERY SELECT
		label,
		true,
		CASE expect_mode
			WHEN 'map' THEN n_preagg > 0 OR has_scope_summary
			WHEN 'two' THEN n_two > 0
			WHEN 'none' THEN n_preagg = 0 AND n_two = 0
			ELSE true
		END;
END $$;

CREATE TABLE entity_clusters (
	id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
	entity_id bigint NOT NULL,
	cluster_id bigint NOT NULL,
	deleted_at timestamptz
);
CREATE UNIQUE INDEX entity_clusters_active_pairs
	ON entity_clusters (entity_id, cluster_id)
	WHERE deleted_at IS NULL;
INSERT INTO entity_clusters (entity_id, cluster_id) VALUES (1, 1), (2, 1), (3, 1), (4, 2);

-- Dedicated map table so 2-dim (deleted_at_nullflag, #key) cube fits within SIFT_PREAGG_MAX_CUBES = 8
CREATE TABLE facts_map (
	id bigint PRIMARY KEY,
	entity_id bigint NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamptz,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_map
SELECT
	g,
	((g - 1) / 8192) + 1,
	CASE ((g - 1) / 8192) + 1
		WHEN 1 THEN DATE '2025-01-01' + ((g - 1) % 365)
		WHEN 2 THEN DATE '2024-01-01' + ((g - 1) % 365)
		ELSE DATE '2024-01-01' + ((g - 1) % 730)
	END,
	CASE WHEN g % 256 = 0 THEN TIMESTAMPTZ '2025-06-01 00:00:00Z' ELSE NULL END,
	format('{"overall":%s,"overall_sub":%s,"metric1":%s}',
		round((4.0 + (g % 61) * 0.1)::numeric, 1),
		round((3.5 + ((g * 3) % 65) * 0.1)::numeric, 1),
		round((4.0 + ((g * 5) % 61) * 0.1)::numeric, 1))::jsonb
FROM generate_series(1, 32768) g;

-- Combined table matching full Section 0 schema (map + list + row cols)
CREATE TABLE facts (
	id bigint PRIMARY KEY,
	entity_id bigint NOT NULL,
	src_id int NOT NULL,
	prod_id int NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamptz,
	region_code text NOT NULL,
	comp boolean NOT NULL,
	kind text NOT NULL,
	doc jsonb NOT NULL,
	items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
	g,
	((g - 1) / 8192) + 1,
	((g - 1) % 4) + 1,
	((g - 1) % 3) + 1,
	CASE ((g - 1) / 8192) + 1
		WHEN 1 THEN DATE '2025-01-01' + ((g - 1) % 365)
		WHEN 2 THEN DATE '2024-01-01' + ((g - 1) % 365)
		ELSE DATE '2024-01-01' + ((g - 1) % 730)
	END,
	CASE WHEN g % 256 = 0 THEN TIMESTAMPTZ '2025-06-01 00:00:00Z' ELSE NULL END,
	(ARRAY['US', 'GB', 'DE', 'BR'])[1 + (g % 4)],
	(g % 2 = 0),
	(ARRAY['a', 'b', 'c'])[1 + (g % 3)],
	format('{"overall":%s,"overall_sub":%s,"metric1":%s}',
		round((4.0 + (g % 61) * 0.1)::numeric, 1),
		round((3.5 + ((g * 3) % 65) * 0.1)::numeric, 1),
		round((4.0 + ((g * 5) % 61) * 0.1)::numeric, 1))::jsonb,
	format(
		'{"entries":[{"cat":"%s","sub":"%s","pol":"%s","score":%s},{"cat":"%s","sub":"%s","pol":"%s","score":%s}]}',
		(ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + (g % 4)],
		(ARRAY['sub_1', 'sub_2', 'sub_3'])[1 + (g % 3)],
		CASE WHEN (g % 10) >= 6 THEN 'pos' WHEN (g % 10) <= 2 THEN 'neg' ELSE 'neu' END,
		round((4.0 + (g % 61) * 0.1)::numeric, 1),
		(ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + ((g + 1) % 4)],
		(ARRAY['sub_1', 'sub_2', 'sub_3'])[1 + ((g + 1) % 3)],
		CASE WHEN ((g + 2) % 10) >= 6 THEN 'pos' WHEN ((g + 2) % 10) <= 2 THEN 'neg' ELSE 'neu' END,
		round((4.5 + ((g * 3) % 55) * 0.1)::numeric, 1)
	)::jsonb
FROM generate_series(1, 32768) g;

VACUUM (FREEZE, ANALYZE) facts_map, facts, entity_clusters;

CREATE INDEX facts_map_r4_col ON facts_map USING sift_col (
	id, entity_id, event_date, deleted_at, doc
) WITH (
	preagg = 'cube(deleted_at)',
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8',
	buckets = 'doc.*: [6.0, 8.0]',
	scope = 'cluster_id: entity_id -> entity_clusters(entity_id, cluster_id) using entity_clusters_active_pairs max_multiplicity(4)'
);

CREATE INDEX facts_r4_col ON facts USING sift_col (
	id, entity_id, src_id, prod_id, event_date, deleted_at, region_code, comp, kind, doc, items
) WITH (
	preagg = 'cube(deleted_at)',
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8, items.entries[]{cat astext, sub astext, pol astext, score float8}',
	buckets = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]',
	scope = 'cluster_id: entity_id -> entity_clusters(entity_id, cluster_id) using entity_clusters_active_pairs max_multiplicity(4)'
);

-- T3: SAGG_COUNT_ROWS (COUNT(DISTINCT f.id)) + bucket FILTERs + deleted_at IS NULL / IS NOT NULL
SELECT * FROM r4_check(
	'T3_map_pk_del_null',
	$$SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 < 6.0) AS n_lt6,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 > 6.0 AND (r.value #>> '{}')::float8 < 8.0) AS n_mid,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 <= 6.0) AS n_le6
	  FROM facts_map f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	    AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-12-31'
	    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	    AND (r.key = 'overall' OR r.key LIKE 'overall_%')
	  GROUP BY 1, 2$$,
	'map'
)
UNION ALL SELECT * FROM r4_check(
	'T3_map_del_not_null',
	$$SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         count(DISTINCT f.id) AS n_rows,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi
	  FROM facts_map f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NOT NULL
	    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	    AND (r.key = 'overall' OR r.key LIKE 'overall_%')
	  GROUP BY 1, 2$$,
	'map'
)
UNION ALL SELECT * FROM r4_check(
	'T3_map_full_parity',
	$$SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows,
	         count(DISTINCT f.entity_id) AS n_ent,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi
	  FROM facts f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	    AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-12-31'
	    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	    AND (r.key = 'overall' OR r.key LIKE 'overall_%')
	  GROUP BY 1, 2$$,
	'parity'
)
-- Non-injective GROUP BY fallback: 'overall' and 'overall_sub' collide onto 'overall'
UNION ALL SELECT * FROM r4_check(
	'T3_non_injective_grouped',
	$$SELECT split_part(r.key, '_', 1) AS k1,
	         count(DISTINCT f.id) AS n_rows,
	         count(*) AS n_elems
	  FROM facts_map f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	    AND (r.key = 'overall' OR r.key LIKE 'overall_%')
	  GROUP BY 1$$,
	'none'
)
-- Non-injective global COUNT(DISTINCT f.id) fallback (multiple keys in doc)
UNION ALL SELECT * FROM r4_check(
	'T3_non_injective_global',
	$$SELECT count(DISTINCT f.id) AS n_rows
	  FROM facts_map f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	    AND (r.key = 'overall' OR r.key LIKE 'overall_%')$$,
	'none'
)
-- T4: map_preagg with periods VALUES <@ (including [) vs [], empty range, NULL range, straddling granule 2)
UNION ALL SELECT * FROM r4_check(
	'T4_map_periods_bounds_straddle',
	$$WITH periods(p, rng) AS (
	    VALUES ('cur', daterange('2025-01-01', '2026-01-01', '[)')),
	           ('prev', daterange('2024-01-01', '2024-12-31', '[]')),
	           ('empty_r', 'empty'::daterange),
	           ('null_r', NULL::daterange),
	           ('old', daterange('2022-01-01', '2022-12-31', '[]'))
	  )
	  SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2, periods.p,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 <= 6.0) AS n_le6,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 > 6.0 AND (r.value #>> '{}')::float8 < 8.0) AS n_mid
	  FROM facts_map f
	  JOIN periods ON f.event_date <@ periods.rng
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	    AND (r.key = 'overall' OR r.key LIKE 'overall_%')
	  GROUP BY 1, 2, 3$$,
	'map'
)
-- Duplicate period labels with overlapping ranges + COUNT(DISTINCT f.id) must fall back cleanly
UNION ALL SELECT * FROM r4_check(
	'T4_dup_period_label_fallback',
	$$WITH periods(p, rng) AS (
	    VALUES ('dup', daterange('2025-01-01', '2025-12-31', '[]')),
	           ('dup', daterange('2025-01-01', '2026-01-01', '[)'))
	  )
	  SELECT r.key, periods.p, count(DISTINCT f.id) AS n_rows
	  FROM facts_map f
	  JOIN periods ON f.event_date <@ periods.rng
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	    AND f.entity_id = 1
	    AND r.key = 'overall'
	  GROUP BY 1, 2$$,
	'none'
)
-- Partial duplicate period overlap: H1 granules fall back, H2 granules (nmatch=1) use preagg
UNION ALL SELECT * FROM r4_check(
	'T4_dup_period_partial_overlap',
	$$WITH periods(p, rng) AS (
	    VALUES ('dup', daterange('2025-01-01', '2025-06-30', '[]')),
	           ('dup', daterange('2025-01-01', '2025-12-31', '[]'))
	  )
	  SELECT r.key, periods.p, count(DISTINCT f.id) AS n_rows
	  FROM facts_map f
	  JOIN periods ON f.event_date <@ periods.rng
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	    AND f.entity_id = 1
	    AND r.key = 'overall'
	  GROUP BY 1, 2$$,
	'map'
)
-- T5/T6: two_preagg with 1-dim cat + periods <@ (clean granules preagg, straddling granule fallback)
UNION ALL SELECT * FROM r4_check(
	'T6_two_1dim_periods',
	$$WITH periods(p, rng) AS (
	    VALUES ('cur', daterange('2025-01-01', '2026-01-01', '[)')),
	           ('prev', daterange('2024-01-01', '2024-12-31', '[]')),
	           ('empty_r', 'empty'::daterange)
	  ),
	  per_fact AS (
	    SELECT f.id, periods.p, e->>'cat' AS cat, avg((e->>'score')::float8) AS score
	    FROM facts f
	    JOIN periods ON f.event_date <@ periods.rng
	    CROSS JOIN LATERAL jsonb_array_elements(f.items->'entries') AS e
	    WHERE f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	    GROUP BY 1, 2, 3
	  )
	  SELECT cat, p, round(avg(score)::numeric, 6) AS avg_s, count(*) AS n_facts,
	         count(DISTINCT id) AS n_distinct_facts,
	         count(*) FILTER (WHERE score >= 8.0) AS n_hi,
	         count(*) FILTER (WHERE score <= 6.0) AS n_le6,
	         count(*) FILTER (WHERE score > 6.0 AND score < 8.0) AS n_mid
	  FROM per_fact GROUP BY 1, 2$$,
	'two'
)
-- T5 & T6 full production shape parity (2-dim + deleted_at IS NULL + distinct entity_id)
UNION ALL SELECT * FROM r4_check(
	'T5_two_full_parity',
	$$WITH per_fact AS (
	    SELECT f.id, f.entity_id, e->>'cat' AS cat, e->>'sub' AS sub, avg((e->>'score')::float8) AS score
	    FROM facts f CROSS JOIN LATERAL jsonb_array_elements(f.items->'entries') AS e
	    WHERE f.deleted_at IS NULL
	      AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-12-31'
	      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	    GROUP BY 1, 2, 3, 4
	  )
	  SELECT cat, sub, round(avg(score)::numeric, 6) AS avg_s, count(*) AS n_facts,
	         count(DISTINCT entity_id) AS n_ent,
	         count(*) FILTER (WHERE score >= 8.0) AS n_hi
	  FROM per_fact GROUP BY 1, 2$$,
	'parity'
)
UNION ALL SELECT * FROM r4_check(
	'T6_two_full_periods_parity',
	$$WITH periods(p, rng) AS (
	    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
	           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
	  ),
	  per_fact AS (
	    SELECT f.id, f.entity_id, periods.p, e->>'cat' AS cat, e->>'sub' AS sub, avg((e->>'score')::float8) AS score
	    FROM facts f
	    JOIN periods ON f.event_date <@ periods.rng
	    CROSS JOIN LATERAL jsonb_array_elements(f.items->'entries') AS e
	    WHERE f.deleted_at IS NULL
	      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	    GROUP BY 1, 2, 3, 4, 5
	  )
	  SELECT cat, sub, p, round(avg(score)::numeric, 6) AS avg_s, count(*) AS n_facts,
	         count(DISTINCT entity_id) AS n_ent,
	         count(*) FILTER (WHERE score >= 8.0) AS n_hi
	  FROM per_fact GROUP BY 1, 2, 3$$,
	'parity'
)
-- T6 duplicate period labels with overlapping ranges (no outer COUNT(DISTINCT)) must fall back cleanly
UNION ALL SELECT * FROM r4_check(
	'T6_two_dup_period_label_fallback',
	$$WITH periods(p, rng) AS (
	    VALUES ('dup', daterange('2025-01-01', '2025-12-31', '[]')),
	           ('dup', daterange('2025-01-01', '2026-01-01', '[)'))
	  ),
	  per_fact AS (
	    SELECT f.id, periods.p, e->>'cat' AS cat, avg((e->>'score')::float8) AS score
	    FROM facts f
	    JOIN periods ON f.event_date <@ periods.rng
	    CROSS JOIN LATERAL jsonb_array_elements(f.items->'entries') AS e
	    WHERE f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	    GROUP BY 1, 2, 3
	  )
	  SELECT cat, p, round(avg(score)::numeric, 6) AS avg_s, count(*) AS n_facts,
	         count(*) FILTER (WHERE score >= 8.0) AS n_hi
	  FROM per_fact GROUP BY 1, 2$$,
	'none'
)
-- T6 duplicate period labels on 2025 + disjoint 2024 period: 2025 granules fall back, 2024 granule uses preagg
UNION ALL SELECT * FROM r4_check(
	'T6_two_dup_period_mixed_preagg',
	$$WITH periods(p, rng) AS (
	    VALUES ('dup', daterange('2025-01-01', '2025-12-31', '[]')),
	           ('dup', daterange('2025-01-01', '2026-01-01', '[)')),
	           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
	  ),
	  per_fact AS (
	    SELECT f.id, periods.p, e->>'cat' AS cat, avg((e->>'score')::float8) AS score
	    FROM facts f
	    JOIN periods ON f.event_date <@ periods.rng
	    CROSS JOIN LATERAL jsonb_array_elements(f.items->'entries') AS e
	    WHERE f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	    GROUP BY 1, 2, 3
	  )
	  SELECT cat, p, round(avg(score)::numeric, 6) AS avg_s, count(*) AS n_facts,
	         count(*) FILTER (WHERE score >= 8.0) AS n_hi
	  FROM per_fact GROUP BY 1, 2$$,
	'two'
);

-- Scope scan once=true unnest path (scan.c:670)
BEGIN;
SET LOCAL enable_hashjoin = off;
SET LOCAL enable_material = off;
SELECT * FROM r4_check(
	'R4_scope_scan_once_unnest',
	$$SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         count(DISTINCT f.id) AS n_rows,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi
	  FROM facts_map f
	  JOIN entity_clusters ec ON ec.entity_id = f.entity_id
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE ec.deleted_at IS NULL AND ec.cluster_id = 1
	    AND f.deleted_at IS NULL
	    AND (r.key = 'overall' OR r.key LIKE 'overall_%')
	  GROUP BY 1, 2$$,
	'map'
);
ROLLBACK;

-- Dirty granule (DELETE + UPDATE) + L0 unvacuumed INSERT mixed with clean granules
DELETE FROM facts_map WHERE id BETWEEN 100 AND 120;
UPDATE facts_map SET doc = '{"overall":9.5,"overall_sub":4.0,"metric1":8.5}'::jsonb WHERE id BETWEEN 200 AND 210;
INSERT INTO facts_map
SELECT
	32768 + g, 1, DATE '2025-05-01' + (g % 30), NULL,
	'{"overall":9.0,"overall_sub":7.0,"metric1":5.0}'::jsonb
FROM generate_series(1, 200) g;

DELETE FROM facts WHERE id BETWEEN 100 AND 120;
UPDATE facts SET items = '{"entries":[{"cat":"cat_a","sub":"sub_1","pol":"pos","score":9.0}]}'::jsonb WHERE id BETWEEN 200 AND 210;
INSERT INTO facts
SELECT
	32768 + g, 1, 1, 1, DATE '2025-05-01' + (g % 30), NULL, 'US', true, 'a',
	'{"overall":9.0,"overall_sub":7.0,"metric1":5.0}'::jsonb,
	'{"entries":[{"cat":"cat_a","sub":"sub_1","pol":"pos","score":9.0}]}'::jsonb
FROM generate_series(1, 200) g;

SELECT * FROM r4_check(
	'R4_dirty_and_l0_map_periods',
	$$WITH periods(p, rng) AS (
	    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
	           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
	  )
	  SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2, periods.p,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi
	  FROM facts_map f
	  JOIN periods ON f.event_date <@ periods.rng
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	    AND (r.key = 'overall' OR r.key LIKE 'overall_%')
	  GROUP BY 1, 2, 3$$,
	'map'
)
UNION ALL SELECT * FROM r4_check(
	'R4_dirty_and_l0_two_periods',
	$$WITH periods(p, rng) AS (
	    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
	           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
	  ),
	  per_fact AS (
	    SELECT f.id, periods.p, e->>'cat' AS cat, avg((e->>'score')::float8) AS score
	    FROM facts f
	    JOIN periods ON f.event_date <@ periods.rng
	    CROSS JOIN LATERAL jsonb_array_elements(f.items->'entries') AS e
	    WHERE f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	    GROUP BY 1, 2, 3
	  )
	  SELECT cat, p, round(avg(score)::numeric, 6) AS avg_s, count(*) AS n_facts,
	         count(*) FILTER (WHERE score >= 8.0) AS n_hi
	  FROM per_fact GROUP BY 1, 2$$,
	'two'
);

-- NULL event_date parity with periods <@:
--   granule 0 (id 1..8192): non-null 2025 dates (answered from stored aggregates)
--   granule 1 (id 8193..16384): 50% NULL dates + 50% 2025 dates (falls back cleanly)
--   granule 2 (id 16385..24576): 100% NULL dates (skipped cleanly)
CREATE TABLE facts_null_dt (
	id bigint PRIMARY KEY,
	grp int NOT NULL,
	event_date date,
	doc jsonb NOT NULL,
	items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_null_dt
SELECT
	g,
	(g - 1) / 8192,
	CASE
		WHEN (g - 1) / 8192 = 0 THEN DATE '2025-02-01' + (g % 200)
		WHEN (g - 1) / 8192 = 1 THEN CASE WHEN g % 2 = 0 THEN DATE '2025-02-01' + (g % 200) ELSE NULL END
		ELSE NULL
	END,
	format('{"overall":%s}', round((4.0 + (g % 61) * 0.1)::numeric, 1))::jsonb,
	format('{"entries":[{"cat":"%s","score":%s}]}', (ARRAY['c1', 'c2'])[1 + (g % 2)], round((4.0 + (g % 61) * 0.1)::numeric, 1))::jsonb
FROM generate_series(1, 24576) g;

VACUUM (FREEZE, ANALYZE) facts_null_dt;
CREATE INDEX facts_null_dt_col ON facts_null_dt USING sift_col (id, grp, event_date, doc, items)
	WITH (key_order = 'grp, id', paths = 'doc.* float8, items.entries[]{cat astext, score float8}', buckets = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]');
VACUUM (FREEZE, ANALYZE) facts_null_dt;

SELECT * FROM r4_check(
	'R4_null_dates_map_periods',
	$$WITH periods(p, rng) AS (
	    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
	           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
	  )
	  SELECT r.key, periods.p, count(DISTINCT f.id) AS n_rows, count(*) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi
	  FROM facts_null_dt f
	  JOIN periods ON f.event_date <@ periods.rng
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  GROUP BY 1, 2$$,
	'map'
)
UNION ALL SELECT * FROM r4_check(
	'R4_null_dates_two_periods',
	$$WITH periods(p, rng) AS (
	    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
	           ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
	  ),
	  per_fact AS (
	    SELECT f.id, periods.p, e->>'cat' AS cat, avg((e->>'score')::float8) AS score
	    FROM facts_null_dt f
	    JOIN periods ON f.event_date <@ periods.rng
	    CROSS JOIN LATERAL jsonb_array_elements(f.items->'entries') AS e
	    GROUP BY 1, 2, 3
	  )
	  SELECT cat, p, count(*) AS n_facts, round(avg(score)::numeric, 6) AS avg_s
	  FROM per_fact GROUP BY 1, 2$$,
	'two'
);

DROP FUNCTION r4_check(text, text, text);
DROP TABLE facts_null_dt, facts_map, facts, entity_clusters;
