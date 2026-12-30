-- A walk in global order tests a condition on the columns of the units: the columns only the condition names join the ones of the sort keys after the walk has begun
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = on;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE fc AS SELECT i AS id, i % 60 AS d, i % 2 AS a, i % 3 AS b, i % 5 AS c, i % 7 AS e, i % 11 AS f FROM generate_series(1, 20000) i;
CREATE TABLE fc_heap AS SELECT * FROM fc;
CREATE INDEX fc_i ON fc USING sift_col (id, d, a, b, c, e, f) WITH (order_array_columns = 'd');
VACUUM (FREEZE, ANALYZE) fc;
ANALYZE fc_heap;
CREATE FUNCTION walked(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a int[]; b int[]; walks bigint;
BEGIN
	PERFORM sift._test_gorder_answered(true);
	EXECUTE format('SELECT array_agg(x) FROM (%s) r(x)', format(q, 'fc')) INTO a;
	walks := sift._test_gorder_answered(true);
	EXECUTE format('SELECT array_agg(x) FROM (%s) r(x)', format(q, 'fc_heap')) INTO b;
	RETURN CASE WHEN a IS DISTINCT FROM b THEN 'DIFFERS' WHEN walks > 0 THEN 'global order' ELSE 'units' END;
END $$;
SET sift.agg_force = on;
SET enable_seqscan = off;
SET enable_sort = off;
SELECT cond, walked('SELECT id FROM %I WHERE ' || cond || ' ORDER BY d, id LIMIT 200') AS sort_columns,
	   walked('SELECT d FROM %I WHERE ' || cond || ' ORDER BY d LIMIT 200') AS sort_column,
	   walked('SELECT id FROM %I WHERE ' || cond || ' ORDER BY d DESC, id LIMIT 50 OFFSET 200') AS skipped
FROM unnest(ARRAY['a <> 1', 'a <> 1 AND b <> 1 AND c <> 1', 'a <> 1 AND b <> 1 AND c <> 1 AND e <> 1 AND f <> 1']) cond;
DROP TABLE fc, fc_heap;
DROP FUNCTION walked(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift CASCADE;
