-- Track 10B end-to-end production-scale F2 rollup verification:
--   P0a/P0b: Serial map_preagg & two_preagg (with list nullflag cube)
--   P1a/P1b: Parallel map_preagg & two_preagg
--   P2a/P2b/P2c: COUNT(DISTINCT entity_id) at >64 entities/granule, FILTER on list cube, non-bucketed
--   P3a/P3b/P3c: Mixed-entity entity_id IN + periods VALUES <@ + OR-of-ANDs date WHERE + deleted_at IS NULL
--   P4a/P4b: date_trunc('month', event_date) + periods VALUES <@ in map_preagg & two_preagg
--   P5/P5a/P5b/P5c: O(1) Sift Scope Summary (redundant OR-of-ANDs, COUNT(DISTINCT entity_id), periods + dim filter)
--   Edge cases: NULL dates/entities, leap year 2024-02-29, non-implied OR-of-ANDs, overlapping same-label periods.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE FUNCTION pg_temp.e2e_check(label text, q text, par_workers int)
RETURNS TABLE(test_name text, parity_ok bool, map_hit bool, two_hit bool, scope_summary bool)
LANGUAGE plpgsql AS $$
DECLARE
	l text;
	n_preagg int := 0;
	n_two int := 0;
	has_scope bool := false;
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
		IF l ~ 'Scope Source:\s*Stored summary' THEN
			has_scope := true;
		END IF;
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

	RETURN QUERY SELECT label, true, n_preagg > 0, n_two > 0, has_scope;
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

CREATE TABLE facts_nobucket (
	id bigint PRIMARY KEY,
	entity_id bigint NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamptz,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_nobucket
SELECT id, entity_id, event_date, deleted_at, doc FROM facts WHERE id <= 4096;

CREATE TABLE facts_null_dates (
	id bigint PRIMARY KEY,
	entity_id bigint,
	event_date date,
	deleted_at timestamptz,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_null_dates
SELECT
	g,
	CASE WHEN g % 17 = 0 THEN NULL ELSE 1 + (g % 8) END,
	CASE
		WHEN g % 19 = 0 THEN NULL
		WHEN g % 23 = 0 THEN DATE '2024-02-29'
		ELSE DATE '2024-02-01' + (g % 365)
	END,
	CASE WHEN g % 50 = 0 THEN TIMESTAMPTZ '2025-01-01 00:00:00Z' ELSE NULL END,
	format('{"overall":%s}', round((4.0 + (g % 50) * 0.1)::numeric, 1))::jsonb
FROM generate_series(1, 4096) g;

VACUUM (FREEZE, ANALYZE) facts, facts_nobucket, facts_null_dates, entity_clusters;

CREATE INDEX facts_10b_e2e_col ON facts USING sift_col (
	id, entity_id, tenant_id, src_id, event_date, deleted_at, doc, items
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8, items.entries[]{cat astext, sub astext, pol astext, score float8}',
	buckets = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]',
	scope = 'cluster_id: entity_id -> entity_clusters(entity_id, cluster_id) using entity_clusters_active_pairs max_multiplicity(4)'
);

CREATE INDEX facts_nobucket_e2e_col ON facts_nobucket USING sift_col (
	id, entity_id, event_date, deleted_at, doc
) WITH (
	preagg = 'rollup(doc.*)',
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8'
);

CREATE INDEX facts_null_dates_e2e_col ON facts_null_dates USING sift_col (
	id, entity_id, event_date, deleted_at, doc
) WITH (
	preagg = 'cube(deleted_at)',
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8',
	buckets = 'doc.*: [6.0, 8.0]'
);

SELECT * FROM pg_temp.e2e_check('P0a_ctrl_serial_map',
	$$SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 < 6.0) AS n_lo
	  FROM facts f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY 1, 2$$, 0);

SELECT * FROM pg_temp.e2e_check('P0b_ctrl_serial_two',
	$$SELECT cat, round(avg(avg_score)::numeric, 6) AS avg_s, count(DISTINCT id) AS n_rows,
	         count(DISTINCT id) FILTER (WHERE avg_score >= 8.0) AS n_hi
	  FROM (
	    SELECT f.id, e.cat, avg(e.score) AS avg_score
	    FROM facts f
	    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
	    WHERE f.deleted_at IS NULL
	    GROUP BY f.id, e.cat
	  ) t
	  GROUP BY cat$$, 0);

SELECT * FROM pg_temp.e2e_check('P1a_par_map_preagg',
	$$SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 < 6.0) AS n_lo
	  FROM facts f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY 1, 2$$, 2);

SELECT * FROM pg_temp.e2e_check('P1b_par_two_preagg',
	$$SELECT cat, round(avg(avg_score)::numeric, 6) AS avg_s, count(DISTINCT id) AS n_rows,
	         count(DISTINCT id) FILTER (WHERE avg_score >= 8.0) AS n_hi
	  FROM (
	    SELECT f.id, e.cat, avg(e.score) AS avg_score
	    FROM facts f
	    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
	    WHERE f.deleted_at IS NULL
	    GROUP BY f.id, e.cat
	  ) t
	  GROUP BY cat$$, 2);

SELECT * FROM pg_temp.e2e_check('P2a_map_dist_entity_ovf',
	$$SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows,
	         count(DISTINCT f.entity_id) AS n_ent,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 < 6.0) AS n_lo
	  FROM facts f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY 1, 2$$, 0);

SELECT * FROM pg_temp.e2e_check('P2b_two_dist_entity_filter',
	$$SELECT cat, round(avg(avg_score)::numeric, 6) AS avg_s, count(DISTINCT id) AS n_rows,
	         count(DISTINCT entity_id) AS n_ent,
	         count(DISTINCT entity_id) FILTER (WHERE avg_score >= 8.0) AS n_ent_hi
	  FROM (
	    SELECT f.id, f.entity_id, e.cat, avg(e.score) AS avg_score
	    FROM facts f
	    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
	    WHERE f.deleted_at IS NULL
	    GROUP BY f.id, f.entity_id, e.cat
	  ) t
	  GROUP BY cat$$, 0);

SELECT * FROM pg_temp.e2e_check('P2c_map_dist_entity_nobucket',
	$$SELECT r.key, round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows, count(DISTINCT f.entity_id) AS n_ent
	  FROM facts_nobucket f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY r.key$$, 0);

SELECT * FROM pg_temp.e2e_check('P3a_map_mixed_entity_in',
	$$SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows
	  FROM facts f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	    AND f.entity_id IN (1, 101, 102, 103, 104, 105)
	  GROUP BY 1, 2$$, 0);

SELECT * FROM pg_temp.e2e_check('P3b_map_in_periods_or',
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
	  GROUP BY 1, 2, 3$$, 0);

SELECT * FROM pg_temp.e2e_check('P3c_two_in_periods_or',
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
	  GROUP BY period, cat$$, 0);

SELECT * FROM pg_temp.e2e_check('P4a_map_per_month_periods',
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
	  GROUP BY 1, 2, 3, 4$$, 0);

SELECT * FROM pg_temp.e2e_check('P4b_two_per_month_periods',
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
	  GROUP BY period, m, cat$$, 0);

SELECT * FROM pg_temp.e2e_check('P5_ctrl_scope_periods',
	$$SELECT p.period, count(DISTINCT f.id) AS n_rows,
	         round(avg((f.doc ->> 'overall')::float8)::numeric, 6) AS avg_v
	  FROM facts f
	  JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
	  JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
	               (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
	    ON f.event_date <@ p.range
	  WHERE f.deleted_at IS NULL
	  GROUP BY p.period$$, 0);

SELECT * FROM pg_temp.e2e_check('P5a_scope_periods_or',
	$$SELECT p.period, count(DISTINCT f.id) AS n_rows,
	         round(avg((f.doc ->> 'overall')::float8)::numeric, 6) AS avg_v
	  FROM facts f
	  JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
	  JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
	               (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
	    ON f.event_date <@ p.range
	  WHERE f.deleted_at IS NULL
	    AND ((f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01')
	         OR (f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-07-01'))
	  GROUP BY p.period$$, 0);

SELECT * FROM pg_temp.e2e_check('P5b_scope_dist_entity',
	$$SELECT p.period, count(DISTINCT f.id) AS n_rows, count(DISTINCT f.entity_id) AS n_ent,
	         round(avg((f.doc ->> 'overall')::float8)::numeric, 6) AS avg_v
	  FROM facts f
	  JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
	  JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
	               (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
	    ON f.event_date <@ p.range
	  WHERE f.deleted_at IS NULL
	  GROUP BY p.period$$, 0);

SELECT * FROM pg_temp.e2e_check('P5c_scope_periods_dim_filter',
	$$SELECT p.period, count(DISTINCT f.id) AS n_rows,
	         round(avg((f.doc ->> 'overall')::float8)::numeric, 6) AS avg_v
	  FROM facts f
	  JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
	  JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
	               (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
	    ON f.event_date <@ p.range
	  WHERE f.deleted_at IS NULL
	    AND f.src_id IN (1, 2)
	  GROUP BY p.period$$, 0);

-- Edge cases: NULL dates/entities, leap day 2024-02-29, non-implied OR-of-ANDs, overlapping same-label periods, par=2
SELECT * FROM pg_temp.e2e_check('E_null_dates_leap_month_preagg',
	$$SELECT p.period, date_trunc('month', f.event_date)::date AS m, r.key,
	         count(DISTINCT f.id) AS n_rows, count(DISTINCT f.entity_id) AS n_ent
	  FROM facts_null_dates f
	  JOIN (VALUES (1, daterange('2024-02-01', '2024-02-29', '[]')),
	               (2, daterange('2024-03-01', '2025-02-01', '[)'))) AS p(period, range)
	    ON f.event_date <@ p.range
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	    AND f.entity_id IN (1, 2, 3, NULL)
	  GROUP BY 1, 2, 3$$, 0);

SELECT * FROM pg_temp.e2e_check('E_non_implied_or_fallback',
	$$SELECT p.period, r.key, count(DISTINCT f.id) AS n_rows
	  FROM facts_null_dates f
	  JOIN (VALUES (1, daterange('2024-02-01', '2024-02-28', '[]')),
	               (2, daterange('2024-02-01', '2024-06-01', '[)'))) AS p(period, range)
	    ON f.event_date <@ p.range
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	    AND ((f.event_date >= DATE '2024-02-29' AND f.event_date <= DATE '2024-02-29')
	         OR (f.event_date >= DATE '2024-03-15' AND f.event_date < DATE '2024-04-15'))
	  GROUP BY 1, 2$$, 0);

SELECT * FROM pg_temp.e2e_check('E_overlap_same_label_periods',
	$$SELECT p.period, r.key, count(DISTINCT f.id) AS n_rows
	  FROM facts_null_dates f
	  JOIN (VALUES ('dup', daterange('2024-02-01', '2024-04-01', '[)')),
	               ('dup', daterange('2024-02-01', '2024-06-01', '[)'))) AS p(period, range)
	    ON f.event_date <@ p.range
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY 1, 2$$, 0);

SELECT * FROM pg_temp.e2e_check('E_par_map_month_periods',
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
	  GROUP BY 1, 2, 3, 4$$, 2);

SELECT count(*) = 0 AS e2e_col_check_clean FROM sift.check('facts_10b_e2e_col', true);
SELECT count(*) = 0 AS null_dates_col_check_clean FROM sift.check('facts_null_dates_e2e_col', true);

-- Live DML (DELETE + UPDATE) subtraction parity on SIFT_PDIM_MONTH + leading-row-dim SIFT_PCUBE_LIST with genuine el=NULL cells
CREATE TABLE facts_dml (
	id bigint PRIMARY KEY,
	entity_id bigint NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamptz,
	doc jsonb NOT NULL,
	items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_dml
SELECT
	g,
	1 + (g % 3),
	DATE '2024-01-01' + ((g % 4) * 35),
	CASE WHEN g % 128 = 0 THEN TIMESTAMPTZ '2025-06-15 00:00:00Z' ELSE NULL END,
	format('{"overall":%s}', round((4.0 + (g % 50) * 0.1)::numeric, 1))::jsonb,
	format(
		'{"entries":[{"cat":%s,"score":%s},{"cat":"cat_a","score":%s}]}',
		CASE WHEN g % 16 = 0 THEN 'null' ELSE to_json((ARRAY['cat_a', 'cat_b', 'cat_c'])[1 + (g % 3)])::text END,
		round((4.0 + (g % 55) * 0.1)::numeric, 1),
		round((4.5 + ((g * 3) % 50) * 0.1)::numeric, 1)
	)::jsonb
FROM generate_series(1, 5000) g;

VACUUM (FREEZE, ANALYZE) facts_dml;

CREATE INDEX facts_dml_e2e_col ON facts_dml USING sift_col (
	id, entity_id, event_date, deleted_at, doc, items
) WITH (
	preagg = 'cube(deleted_at: id; entity_id: id; event_date: id)',
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8, items.entries[]{cat astext, score float8}',
	buckets = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]'
);

DELETE FROM facts_dml WHERE id % 100 = 0;
UPDATE facts_dml SET deleted_at = TIMESTAMPTZ '2025-06-15 00:00:00Z' WHERE id % 100 = 16;

SELECT * FROM pg_temp.e2e_check('DML_row_month_live_dv',
	$$SELECT f.entity_id, count(*) AS n_rows, sum(f.id) AS sum_id
	  FROM facts_dml f
	  WHERE f.deleted_at IS NULL
	    AND f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-03-01'
	  GROUP BY f.entity_id$$, 0);

SELECT * FROM pg_temp.e2e_check('DML_map_month_live_dv',
	$$SELECT p.period, date_trunc('month', f.event_date)::date AS m, r.key,
	         round(avg((r.value #>> '{}')::float8)::numeric, 4) AS avg_v,
	         count(DISTINCT f.id) AS n_rows
	  FROM facts_dml f
	  JOIN (VALUES (1, daterange('2024-01-01', '2024-03-01', '[)')),
	               (2, daterange('2024-03-01', '2024-06-01', '[)'))) AS p(period, range)
	    ON f.event_date <@ p.range
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY 1, 2, 3$$, 0);

SELECT * FROM pg_temp.e2e_check('DML_two_month_periods_live_dv',
	$$SELECT period, m, cat, round(avg(avg_score)::numeric, 4) AS avg_s, count(DISTINCT id) AS n_rows
	  FROM (
	    SELECT p.period, date_trunc('month', f.event_date)::date AS m, f.id, e.cat, avg(e.score) AS avg_score
	    FROM facts_dml f
	    JOIN (VALUES (1, daterange('2024-01-01', '2024-03-01', '[)')),
	                 (2, daterange('2024-03-01', '2024-06-01', '[)'))) AS p(period, range)
	      ON f.event_date <@ p.range
	    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
	    WHERE f.deleted_at IS NULL
	    GROUP BY p.period, date_trunc('month', f.event_date)::date, f.id, e.cat
	  ) t
	  GROUP BY period, m, cat$$, 0);

SELECT count(*) = 0 AS dml_col_check_clean FROM sift.check('facts_dml_e2e_col', true);
VACUUM (FREEZE, ANALYZE) facts_dml;
REINDEX INDEX facts_dml_e2e_col;
SELECT count(*) = 0 AS dml_col_check_post_reindex FROM sift.check('facts_dml_e2e_col', true);

SELECT * FROM pg_temp.e2e_check('DML_map_month_post_dml',
	$$SELECT p.period, date_trunc('month', f.event_date)::date AS m, r.key,
	         round(avg((r.value #>> '{}')::float8)::numeric, 4) AS avg_v,
	         count(DISTINCT f.id) AS n_rows
	  FROM facts_dml f
	  JOIN (VALUES (1, daterange('2024-01-01', '2024-03-01', '[)')),
	               (2, daterange('2024-03-01', '2024-06-01', '[)'))) AS p(period, range)
	    ON f.event_date <@ p.range
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY 1, 2, 3$$, 0);

SELECT * FROM pg_temp.e2e_check('DML_two_month_periods_list_el_null',
	$$SELECT period, m, cat, round(avg(avg_score)::numeric, 4) AS avg_s, count(DISTINCT id) AS n_rows
	  FROM (
	    SELECT p.period, date_trunc('month', f.event_date)::date AS m, f.id, e.cat, avg(e.score) AS avg_score
	    FROM facts_dml f
	    JOIN (VALUES (1, daterange('2024-01-01', '2024-03-01', '[)')),
	                 (2, daterange('2024-03-01', '2024-06-01', '[)'))) AS p(period, range)
	      ON f.event_date <@ p.range
	    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
	    WHERE f.deleted_at IS NULL
	    GROUP BY p.period, date_trunc('month', f.event_date)::date, f.id, e.cat
	  ) t
	  GROUP BY period, m, cat$$, 0);

SELECT * FROM pg_temp.e2e_check('DML_two_cat_null',
	$$SELECT cat, round(avg(avg_score)::numeric, 4) AS avg_s, count(DISTINCT id) AS n_rows,
	         count(DISTINCT id) FILTER (WHERE avg_score >= 8.0) AS n_hi
	  FROM (
	    SELECT f.id, e.cat, avg(e.score) AS avg_score
	    FROM facts_dml f
	    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
	    WHERE f.deleted_at IS NULL
	    GROUP BY f.id, e.cat
	  ) t
	  GROUP BY cat$$, 0);

-- UTC boundary-month parity: SIFT_PAG_MONTH_DAY_MIN (4712-05-22 BC) and SIFT_PAG_MONTH_DAY_MAX (294274-04-24)
-- must never silently collapse to 2000-01-01 in map_preagg or two_preagg under UTC.
SET TIME ZONE 'UTC';
CREATE TABLE facts_utc_boundary (
	id bigint PRIMARY KEY,
	entity_id bigint NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamptz,
	doc jsonb NOT NULL,
	items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_utc_boundary
SELECT
	g,
	CASE WHEN g <= 8192 THEN 1 ELSE 2 END,
	CASE
		WHEN g = 8501 THEN DATE '4712-05-22 BC'
		WHEN g = 8502 THEN DATE '294274-04-24'
		ELSE DATE '2024-02-01' + (g % 45)
	END,
	NULL,
	format('{"overall":%s}', round((4.0 + (g % 50) * 0.1)::numeric, 1))::jsonb,
	format('{"entries":[{"cat":"%s","score":%s}]}', (ARRAY['cat_a', 'cat_b'])[1 + (g % 2)], round((4.0 + (g % 50) * 0.1)::numeric, 1))::jsonb
FROM generate_series(1, 8600) g;

VACUUM (FREEZE, ANALYZE) facts_utc_boundary;

CREATE INDEX facts_utc_boundary_col ON facts_utc_boundary USING sift_col (
	id, entity_id, event_date, deleted_at, doc, items
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8, items.entries[]{cat astext, score float8}',
	buckets = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]'
);

SELECT * FROM pg_temp.e2e_check('UTC_boundary_map_month',
	$$SELECT date_trunc('month', f.event_date)::date AS m, r.key,
	         count(DISTINCT f.id) AS n_rows, round(avg((r.value #>> '{}')::float8)::numeric, 4) AS avg_v
	  FROM facts_utc_boundary f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY 1, 2$$, 0);

SELECT * FROM pg_temp.e2e_check('UTC_boundary_two_month',
	$$SELECT m, cat, count(DISTINCT id) AS n_rows, round(avg(avg_score)::numeric, 4) AS avg_s
	  FROM (
	    SELECT date_trunc('month', f.event_date)::date AS m, f.id, e.cat, avg(e.score) AS avg_score
	    FROM facts_utc_boundary f
	    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
	    WHERE f.deleted_at IS NULL
	    GROUP BY date_trunc('month', f.event_date)::date, f.id, e.cat
	  ) t
	  GROUP BY m, cat$$, 0);

SELECT * FROM pg_temp.e2e_check('UTC_boundary_map_periods_wide_span',
	$$SELECT p.period, date_trunc('month', f.event_date)::date AS m, r.key, count(DISTINCT f.id) AS n_rows
	  FROM facts_utc_boundary f
	  JOIN (VALUES (1, daterange('4712-05-01 BC', '4712-06-01 BC', '[)')),
	               (2, daterange('2024-02-01', '2024-04-01', '[)')),
	               (3, daterange('294274-04-01', '294274-05-01', '[)'))) AS p(period, range)
	    ON f.event_date <@ p.range
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY 1, 2, 3$$, 0);

SELECT date_trunc('month', f.event_date)::date AS m, count(DISTINCT f.id) AS n_rows
FROM facts_utc_boundary f
CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
WHERE f.deleted_at IS NULL
GROUP BY 1
ORDER BY 1;

DROP TABLE facts_utc_boundary, facts_dml, facts_null_dates, facts_nobucket, facts, entity_clusters;
