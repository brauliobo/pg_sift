-- A grouping set written twice is summed from its twin: ((), ()) has no set of keys to sum from, its second total is the first one's. The rows equal those of the
-- normal plan across all 4 format/AM flavors (F2/F1 x sift_col/sift_table), with a lookup joined (LEFT and inner), HAVING, an empty input and workers.
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE sd_dims (k int PRIMARY KEY, tag text) WITH (autovacuum_enabled = off);
INSERT INTO sd_dims SELECT g, 't' || g % 5 FROM generate_series(0, 150, 3) g;
CREATE TABLE sd_src (id int PRIMARY KEY, dim int, country text, qty int, amount numeric(10,2)) WITH (autovacuum_enabled = off);
INSERT INTO sd_src SELECT g, g % 211, CASE WHEN g % 17 = 0 THEN NULL ELSE 'c' || g % 6 END, CASE WHEN g % 23 = 0 THEN NULL ELSE g % 31 END, (g % 997) / 7.0
FROM generate_series(1, 30000) g;

SELECT flavor, rel FROM sift_helpers.make_twins(
	'sd_src', 'id, dim, country, qty, amount', '{"rollup_columns": "country, dim"}', prefix => 'sd'
) ORDER BY flavor;
VACUUM (FREEZE, ANALYZE) sd_dims, sd_f2_col, sd_f1_col, sd_f2_tbl, sd_f1_tbl;
SET sift.agg_force = on;

CREATE FUNCTION sd_plan(q text, label text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE l text; n int := 0;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		n := coalesce(substring(l from label || ': (\d+)')::int, n);
	END LOOP;
	RETURN n;
END $$;

CREATE TEMP TABLE sd_queries (n int, q text);
INSERT INTO sd_queries VALUES
 (1, 'SELECT count(*), sum(e.amount), min(e.qty), max(d.tag) FROM @T e LEFT JOIN sd_dims d ON d.k = e.dim GROUP BY GROUPING SETS ((), ())'),
 (2, 'SELECT count(*), count(d.tag), avg(e.qty) FROM @T e LEFT JOIN sd_dims d ON d.k = e.dim GROUP BY GROUPING SETS ((), (), ()) HAVING count(*) > 1'),
 (3, 'SELECT e.country, grouping(e.country), count(*), sum(e.qty) FROM @T e LEFT JOIN sd_dims d ON d.k = e.dim GROUP BY GROUPING SETS ((e.country), (e.country))'),
 (4, 'SELECT e.country, count(*), max(e.amount) FROM @T e JOIN sd_dims d ON d.k = e.dim GROUP BY GROUPING SETS ((e.country), (e.country), (), ())'),
 (5, 'SELECT e.country, d.tag, count(*), min(e.qty) FROM @T e LEFT JOIN sd_dims d ON d.k = e.dim GROUP BY GROUPING SETS ((e.country, d.tag), (e.country), (), ()) HAVING count(*) > 40'),
 (6, 'SELECT count(*), sum(e.qty) FROM @T e LEFT JOIN sd_dims d ON d.k = e.dim WHERE e.id < 0 GROUP BY GROUPING SETS ((), ())'),
 (7, 'SELECT count(*), sum(e.qty) FROM @T e GROUP BY GROUPING SETS ((), ())'),
 (8, 'SELECT e.country, count(*), sum(e.qty), max(e.amount) FROM @T e GROUP BY GROUPING SETS ((e.country), (e.country), (), ())');

SELECT n,
       sift_helpers.assert_parity('serial', q, ARRAY['f2_col', 'f1_col', 'f2_tbl', 'f1_tbl'], 'pushed'),
       sd_plan(replace(q, '@T', 'sd_f2_col'), 'Grouping Sets Derived From Finer Groups') AS f2_col_summed,
       sd_plan(replace(q, '@T', 'sd_f1_col'), 'Grouping Sets Derived From Finer Groups') AS f1_col_summed,
       sd_plan(replace(q, '@T', 'sd_f2_tbl'), 'Grouping Sets Derived From Finer Groups') AS f2_tbl_summed,
       sd_plan(replace(q, '@T', 'sd_f1_tbl'), 'Grouping Sets Derived From Finer Groups') AS f1_tbl_summed
FROM sd_queries ORDER BY n;

SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET max_parallel_workers_per_gather = 3;
SELECT n, sift_helpers.assert_parity('parallel', q, ARRAY['f2_col', 'f1_col', 'f2_tbl', 'f1_tbl'], 'pushed')
FROM sd_queries ORDER BY n;
SELECT f, sd_plan(replace(q, '@T', f), 'Workers Launched') > 0 AS workers
FROM sd_queries, unnest(ARRAY['sd_f2_col', 'sd_f1_col', 'sd_f2_tbl', 'sd_f1_tbl']) f
WHERE n = 1 ORDER BY f;

DROP FUNCTION sd_plan(text, text);
DROP TABLE sd_f2_col, sd_f1_col, sd_f2_tbl, sd_f1_tbl, sd_src, sd_dims;
DROP EXTENSION pg_sift_helpers;
