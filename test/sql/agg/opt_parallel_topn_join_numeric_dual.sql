CREATE EXTENSION pg_sift;
SET client_min_messages = warning;

CREATE TABLE facts (id int, dim_a_id int, category_id int, value_num numeric, counter_a int);
CREATE TABLE facts_col (LIKE facts) WITH (parallel_workers = 2);
CREATE TABLE facts_table (LIKE facts) USING sift_table WITH (parallel_workers = 2);
CREATE TABLE dim_a (id int PRIMARY KEY, value_num numeric, label text);
INSERT INTO dim_a SELECT i, i * 1.25, repeat('a', i + 8) FROM generate_series(0, 10) i;
INSERT INTO facts
SELECT i, i % 13, i % 5, CASE WHEN i % 13 = 0 THEN NULL
                            WHEN i % 17 = 0 THEN 'NaN'::numeric
                            WHEN i % 2 = 0 THEN round(((i % 11) - 5)::numeric / 2, 1)
                            ELSE round(((i % 11) - 5)::numeric / 2, 3) END,
       CASE WHEN i % 23 <> 0 THEN i % 17 END
FROM generate_series(1, 1024) i;
INSERT INTO facts_col SELECT * FROM facts WHERE id <= 512;
INSERT INTO facts_table SELECT * FROM facts WHERE id <= 512;
CREATE INDEX facts_col_idx ON facts_col USING sift_col (id, dim_a_id, category_id, value_num, counter_a);
VACUUM (FREEZE) facts_col;
VACUUM (FREEZE) facts_table;
INSERT INTO facts_col SELECT * FROM facts WHERE id > 512;
INSERT INTO facts_table SELECT * FROM facts WHERE id > 512;
ANALYZE facts_col;
ANALYZE facts_table;
ANALYZE facts;
ANALYZE dim_a;

SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET parallel_leader_participation = off;
SET min_parallel_table_scan_size = 0;
SET seq_page_cost = 10000;

CREATE FUNCTION check_parallel(shape text, statement text, node text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	rel text;
	expected jsonb;
	actual jsonb;
	plan jsonb;
	q text;
BEGIN
	EXECUTE format('SELECT jsonb_agg(to_jsonb(r) ORDER BY r.key) FROM (%s) r', format(statement, 'facts')) INTO expected;
	FOREACH rel IN ARRAY ARRAY['facts_col', 'facts_table'] LOOP
		q := format(statement, rel);
		EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q INTO plan;
		IF NOT jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == $node && @."Parallel Aware" == true)',
		                        jsonb_build_object('node', node))
		   OR NOT jsonb_path_exists(plan, '$.**."Workers Launched" ? (@ >= 1)') THEN
			RAISE EXCEPTION '% did not run in a worker on %: %', shape, rel, plan;
		END IF;
		EXECUTE format('SELECT jsonb_agg(to_jsonb(r) ORDER BY r.key) FROM (%s) r', q) INTO actual;
		IF actual IS DISTINCT FROM expected THEN
			RAISE EXCEPTION '% differs from heap on %', shape, rel;
		END IF;
	END LOOP;
	RETURN shape;
END $$;

\pset format unaligned
SELECT check_parallel('row Top-N',
	'SELECT id AS key, counter_a FROM %I ORDER BY counter_a DESC NULLS LAST, id OFFSET 5 LIMIT 20',
	'Sift Ordered Scan');
SELECT check_parallel('row Top-N with ties',
	'SELECT id AS key, counter_a FROM %I ORDER BY counter_a DESC NULLS LAST FETCH FIRST 3 ROWS WITH TIES',
	'Sift Ordered Scan');
SELECT check_parallel('joined row Top-N',
	'SELECT f.id AS key, d.label FROM %I f JOIN dim_a d ON d.id = f.dim_a_id
	 ORDER BY f.counter_a ASC NULLS FIRST, f.id OFFSET 5 LIMIT 20',
	'Sift Ordered Scan');
SELECT check_parallel('joined measures',
	'SELECT f.category_id AS key, sum(d.value_num) AS total, min(d.label), sum(d.value_num + f.counter_a) AS adjusted_total,
	        count(d.value_num + 1) FROM %I f LEFT JOIN dim_a d ON d.id = f.dim_a_id GROUP BY 1',
	'Sift Aggregate');
SELECT check_parallel('numeric key',
	'SELECT value_num AS key, count(*) FROM %I GROUP BY 1',
	'Sift Aggregate');

DROP FUNCTION check_parallel(text, text, text);
DROP TABLE facts, facts_col, facts_table, dim_a;
DROP EXTENSION pg_sift;
