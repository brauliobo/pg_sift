-- Track 10B-1: Parallel map_preagg/two_preagg and F2 preagg costing
--   P0a/P0b: Serial map_preagg & two_preagg controls
--   P1a: Parallel map_preagg (answered from stored aggregates > 0 under Gather)
--   P1b: Parallel two_preagg (serial inner arm preserved, Pre-Aggregated Granules > 0)
--   P1c: F2 preagg costing keeps cheap stored-aggregate scan serial vs parallel raw scan
--   P1d: Non-preagg parallel unnest still runs in parallel with exact PG parity
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE FUNCTION r10b1_check(label text, q text, par_workers int, setup_cost text DEFAULT NULL, tuple_cost text DEFAULT NULL)
RETURNS TABLE(test_name text, parity_ok bool, map_preagg_hit bool, two_preagg_hit bool, workers_planned int)
LANGUAGE plpgsql AS $$
DECLARE
	l text;
	n_preagg int := 0;
	n_two int := 0;
	n_w int := 0;
	sift_ans text;
	pg_ans text;
BEGIN
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);
	PERFORM set_config('max_parallel_workers_per_gather', par_workers::text, true);
	IF par_workers > 0 THEN
		PERFORM set_config('parallel_setup_cost', coalesce(setup_cost, '0'), true);
		PERFORM set_config('parallel_tuple_cost', coalesce(tuple_cost, '0'), true);
		PERFORM set_config('min_parallel_table_scan_size', '0', true);
		PERFORM set_config('min_parallel_index_scan_size', '0', true);
	ELSE
		PERFORM set_config('parallel_setup_cost', '1000', true);
		PERFORM set_config('parallel_tuple_cost', '0.1', true);
	END IF;

	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) ' || q LOOP
		n_preagg := n_preagg + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0);
		n_two := n_two + coalesce(substring(l from 'Pre-Aggregated Granules:\s*(\d+)')::int, 0);
		n_w := n_w + coalesce(substring(l from 'Workers Planned:\s*(\d+)')::int, 0);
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

	RETURN QUERY SELECT label, true, n_preagg > 0, n_two > 0, n_w;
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

CREATE INDEX facts_10b1_col ON facts USING sift_col (
	id, entity_id, tenant_id, src_id, event_date, deleted_at, doc, items
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8, items.entries[]{cat astext, sub astext, pol astext, score float8}',
	buckets = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]',
	preagg = 'cube(deleted_at); rollup(doc.*)',
	scope = 'cluster_id: entity_id -> entity_clusters(entity_id, cluster_id) using entity_clusters_active_pairs max_multiplicity(4)'
);

SELECT * FROM r10b1_check('P0a_ctrl_serial_map',
	$$SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 < 6.0) AS n_lo
	  FROM facts f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY 1, 2$$, 0)
UNION ALL
SELECT * FROM r10b1_check('P0b_ctrl_serial_two',
	$$SELECT cat, round(avg(avg_score)::numeric, 6) AS avg_s, count(DISTINCT id) AS n_rows,
	         count(DISTINCT id) FILTER (WHERE avg_score >= 8.0) AS n_hi
	  FROM (
	    SELECT f.id, e.cat, avg(e.score) AS avg_score
	    FROM facts f
	    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
	    WHERE f.deleted_at IS NULL
	    GROUP BY f.id, e.cat
	  ) t
	  GROUP BY cat$$, 0)
UNION ALL
SELECT * FROM r10b1_check('P1a_par_map_preagg',
	$$SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 < 6.0) AS n_lo
	  FROM facts f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY 1, 2$$, 2)
UNION ALL
SELECT * FROM r10b1_check('P1b_par_two_preagg',
	$$SELECT cat, round(avg(avg_score)::numeric, 6) AS avg_s, count(DISTINCT id) AS n_rows,
	         count(DISTINCT id) FILTER (WHERE avg_score >= 8.0) AS n_hi
	  FROM (
	    SELECT f.id, e.cat, avg(e.score) AS avg_score
	    FROM facts f
	    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
	    WHERE f.deleted_at IS NULL
	    GROUP BY f.id, e.cat
	  ) t
	  GROUP BY cat$$, 2)
UNION ALL
SELECT * FROM r10b1_check('P1c_cost_serial_preagg',
	$$SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows
	  FROM facts f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE f.deleted_at IS NULL
	  GROUP BY 1, 2$$, 2, '50', '0.005')
UNION ALL
SELECT * FROM r10b1_check('P1c_cost_par_raw',
	$$SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows
	  FROM facts f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE (f.id % 4) <> 0
	  GROUP BY 1, 2$$, 2, '50', '0.005')
UNION ALL
SELECT * FROM r10b1_check('P1d_par_non_preagg',
	$$SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	         count(DISTINCT f.id) AS n_rows
	  FROM facts f
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  WHERE (f.id % 4) = 1
	  GROUP BY 1, 2$$, 2);

DROP TABLE facts, entity_clusters;
DROP FUNCTION r10b1_check(text, text, int, text, text);
