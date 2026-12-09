-- Track 10B-3 F2 pre-aggregate cube/periods regression test:
--   P0b: SIFT_PCUBE_LIST nullflag cube (two_preagg 5/5 on soft-delete granules)
--   P3a-P3c: mixed-entity IN + periods VALUES <@ + OR-of-ANDs date WHERE + deleted_at IS NULL
--   P4a-P4b: per=month (date_trunc('month', event_date)::date) + periods VALUES <@
--   Edge cases: NULL dates/entities, empty/NULL IN, non-implied OR-of-ANDs, leap year 2024-02-29,
--               non-month truncations, infinity dates, and exact parity vs sift.enable_agg = off.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE FUNCTION c10b3_check(label text, q text)
RETURNS TABLE(test_name text, parity_ok bool, map_preagg int, two_preagg int)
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

	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) ' || q LOOP
		n_preagg := n_preagg + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0);
		n_two := n_two + coalesce(substring(l from 'Pre-Aggregated Granules:\s*(\d+)')::int, 0);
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
		RAISE EXCEPTION '% parity mismatch:\nsift=%\npg=%', label, sift_ans, pg_ans;
	END IF;

	RETURN QUERY SELECT label, true, n_preagg, n_two;
END $$;

CREATE TABLE entity_clusters (
	id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
	entity_id bigint NOT NULL,
	cluster_id bigint NOT NULL,
	deleted_at timestamptz
) WITH (autovacuum_enabled = false);

CREATE UNIQUE INDEX entity_clusters_active_pairs
	ON entity_clusters (entity_id, cluster_id)
	WHERE deleted_at IS NULL;

INSERT INTO entity_clusters (entity_id, cluster_id)
SELECT e, 1 FROM unnest(ARRAY[1, 2]) e
UNION ALL
SELECT g, 1 FROM generate_series(101, 200) g
UNION ALL
SELECT g, 2 FROM generate_series(201, 300) g;

CREATE TABLE facts (
	id bigint PRIMARY KEY,
	entity_id bigint NOT NULL,
	tenant_id bigint,
	src_id int NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamptz,
	doc jsonb NOT NULL,
	items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
	g,
	CASE
		WHEN g <= 4096 THEN 1
		WHEN g <= 8192 THEN 2
		ELSE 101 + ((g - 8193) % 200)
	END AS entity_id,
	CASE WHEN g % 37 = 0 THEN NULL ELSE 10 + (g % 5) END AS tenant_id,
	1 + (g % 4) AS src_id,
	CASE
		WHEN g <= 4096 THEN DATE '2025-01-01' + (((g - 1) * 180) / 4096)
		WHEN g <= 8192 THEN DATE '2024-01-01' + (((g - 4097) * 180) / 4096)
		ELSE DATE '2024-01-01' + ((g - 8193) % 540)
	END AS event_date,
	CASE WHEN g > 4096 AND g <= 8192 AND g % 128 = 0 THEN TIMESTAMPTZ '2025-06-15 00:00:00Z' ELSE NULL END AS deleted_at,
	format('{"overall":%s,"overall_sub":%s,"metric1":%s}',
		round((4.0 + (g % 61) * 0.1)::numeric, 1),
		round((3.5 + ((g * 3) % 65) * 0.1)::numeric, 1),
		round((4.0 + ((g * 5) % 61) * 0.1)::numeric, 1))::jsonb AS doc,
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
	)::jsonb AS items
FROM generate_series(1, 12288) g;

VACUUM (FREEZE, ANALYZE) facts, entity_clusters;

CREATE INDEX facts_10b3_col ON facts USING sift_col (
	id, entity_id, tenant_id, src_id, event_date, deleted_at, doc, items
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8, items.entries[]{cat astext, sub astext, pol astext, score float8}',
	buckets = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]',
	preagg = 'cube(src_id: tenant_id; deleted_at; entity_id); rollup(doc.*)',
	scope = 'cluster_id: entity_id -> entity_clusters(entity_id, cluster_id) using entity_clusters_active_pairs max_multiplicity(4)'
);

-- Core 10B-3 targets (P0a/P0b + P3a/P3b/P3c + P4a/P4b + row preagg hit)
SELECT * FROM c10b3_check('P0a_ctrl_serial_map',
	$$SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi
	  FROM facts f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY 1, 2$$);

SELECT * FROM c10b3_check('P0b_ctrl_serial_two',
	$$SELECT cat, round(avg(avg_score)::numeric, 6) AS avg_s, count(DISTINCT id) AS n_rows,
	         count(DISTINCT id) FILTER (WHERE avg_score >= 8.0) AS n_hi
	  FROM (
	    SELECT f.id, e.cat, avg(e.score) AS avg_score
	    FROM facts f
	    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
	    WHERE f.deleted_at IS NULL
	    GROUP BY f.id, e.cat
	  ) t
	  GROUP BY cat$$);

SELECT * FROM c10b3_check('R_row_preagg_in',
	$$SELECT src_id, count(*) AS n, sum(tenant_id) AS sum_t
	  FROM facts
	  WHERE deleted_at IS NULL
	    AND entity_id IN (1, 2)
	    AND event_date >= DATE '2024-01-01' AND event_date < DATE '2025-07-01'
	  GROUP BY src_id$$);

SELECT * FROM c10b3_check('P3a_map_mixed_entity_in',
	$$SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows
	  FROM facts f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	    AND f.entity_id IN (1, 101, 102, 103, 104, 105)
	  GROUP BY 1, 2$$);

SELECT * FROM c10b3_check('P3b_map_in_periods_or',
	$$SELECT p.period, split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows
	  FROM facts f
	  JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
	               (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
	    ON f.event_date <@ p.range
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	    AND f.entity_id IN (1, 2, 101, 102, 103)
	    AND ((f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01')
	         OR (f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-07-01'))
	  GROUP BY 1, 2, 3$$);

SELECT * FROM c10b3_check('P3c_two_in_periods_or',
	$$SELECT period, cat, round(avg(avg_score)::numeric, 6) AS avg_s, count(DISTINCT id) AS n_rows
	  FROM (
	    SELECT p.period, f.id, e.cat, avg(e.score) AS avg_score
	    FROM facts f
	    JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
	                 (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
	      ON f.event_date <@ p.range
	    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
	    WHERE f.deleted_at IS NULL
	      AND f.entity_id IN (1, 2, 101, 102, 103)
	      AND ((f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01')
	           OR (f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-07-01'))
	    GROUP BY p.period, f.id, e.cat
	  ) t
	  GROUP BY period, cat$$);

SELECT * FROM c10b3_check('P4a_map_per_month_periods',
	$$SELECT p.period, date_trunc('month', f.event_date)::date AS m,
	         split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows
	  FROM facts f
	  JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
	               (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
	    ON f.event_date <@ p.range
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY 1, 2, 3, 4$$);

SELECT * FROM c10b3_check('P4b_two_per_month_periods',
	$$SELECT period, m, cat, round(avg(avg_score)::numeric, 6) AS avg_s, count(DISTINCT id) AS n_rows
	  FROM (
	    SELECT p.period, date_trunc('month', f.event_date)::date AS m, f.id, e.cat, avg(e.score) AS avg_score
	    FROM facts f
	    JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
	                 (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
	      ON f.event_date <@ p.range
	    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
	    WHERE f.deleted_at IS NULL
	    GROUP BY p.period, date_trunc('month', f.event_date)::date, f.id, e.cat
	  ) t
	  GROUP BY period, m, cat$$);

-- Adversarial edge cases: NULL dates/entities, leap year 2024-02-29, empty/NULL IN,
-- non-implied OR-of-ANDs, non-month truncations, and infinity dates.
CREATE TABLE facts_edge (
	id bigint PRIMARY KEY,
	entity_id bigint,
	event_date date,
	deleted_at timestamptz,
	doc jsonb NOT NULL,
	items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_edge
SELECT
	g,
	CASE WHEN g % 17 = 0 THEN NULL ELSE 1 + (g % 10) END,
	CASE
		WHEN g % 19 = 0 THEN NULL
		WHEN g % 23 = 0 THEN DATE '2024-02-29'
		WHEN g % 29 = 0 THEN DATE 'infinity'
		ELSE DATE '2024-02-01' + (g % 400)
	END,
	CASE WHEN g % 50 = 0 THEN TIMESTAMPTZ '2025-01-01 00:00:00Z' ELSE NULL END,
	format('{"overall":%s}', round((4.0 + (g % 50) * 0.1)::numeric, 1))::jsonb,
	format('{"entries":[{"cat":"%s","score":%s}]}',
		(ARRAY['c1', 'c2'])[1 + (g % 2)],
		round((4.0 + (g % 50) * 0.1)::numeric, 1))::jsonb
FROM generate_series(1, 4096) g;

VACUUM (FREEZE, ANALYZE) facts_edge;

CREATE INDEX facts_edge_col ON facts_edge USING sift_col (
	id, entity_id, event_date, deleted_at, doc, items
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8, items.entries[]{cat astext, score float8}',
	buckets = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]'
);

SELECT * FROM c10b3_check('E1_null_dates_entities_month_periods',
	$$SELECT p.period, date_trunc('month', f.event_date)::date AS m, r.key,
	         count(DISTINCT f.id) AS n_rows, count(DISTINCT f.entity_id) AS n_ent
	  FROM facts_edge f
	  JOIN (VALUES (1, daterange('2024-02-01', '2024-02-29', '[]')),
	               (2, daterange('2024-03-01', '2025-03-01', '[)'))) AS p(period, range)
	    ON f.event_date <@ p.range
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	    AND f.entity_id IN (1, 2, 3, NULL)
	  GROUP BY 1, 2, 3$$);

SELECT * FROM c10b3_check('E2_leap_day_and_midmonth_non_implied_or',
	$$SELECT p.period, r.key, count(DISTINCT f.id) AS n_rows
	  FROM facts_edge f
	  JOIN (VALUES (1, daterange('2024-02-01', '2024-02-28', '[]')),
	               (2, daterange('2024-02-01', '2024-06-01', '[)'))) AS p(period, range)
	    ON f.event_date <@ p.range
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	    AND ((f.event_date >= DATE '2024-02-29' AND f.event_date <= DATE '2024-02-29')
	         OR (f.event_date >= DATE '2024-03-15' AND f.event_date < DATE '2024-04-15'))
	  GROUP BY 1, 2$$);

SELECT * FROM c10b3_check('E3_empty_in_set',
	$$SELECT r.key, count(DISTINCT f.id) AS n_rows
	  FROM facts_edge f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	    AND f.entity_id = ANY ('{}'::bigint[])
	  GROUP BY 1$$);

SELECT * FROM c10b3_check('E4_non_month_trunc_and_infinity',
	$$SELECT date_trunc('day', f.event_date)::date AS d, r.key, count(DISTINCT f.id) AS n_rows
	  FROM facts_edge f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY 1, 2$$);

SELECT * FROM c10b3_check('E5_two_leap_null_dates',
	$$SELECT period, m, cat, count(DISTINCT id) AS n_rows
	  FROM (
	    SELECT p.period, date_trunc('month', f.event_date)::date AS m, f.id, e.cat, avg(e.score) AS avg_score
	    FROM facts_edge f
	    JOIN (VALUES (1, daterange('2024-02-01', '2024-02-29', '[]')),
	                 (2, daterange('2024-03-01', '2025-03-01', '[)'))) AS p(period, range)
	      ON f.event_date <@ p.range
	    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
	    WHERE f.deleted_at IS NULL
	    GROUP BY 1, 2, 3, 4
	  ) t
	  GROUP BY period, m, cat$$);

DROP FUNCTION c10b3_check(text, text);
DROP TABLE facts_edge, facts, entity_clusters;
