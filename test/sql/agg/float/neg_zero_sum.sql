-- SUM of float8 and float4 keeps the sign of -0.0 as PostgreSQL's float8pl and float4pl from the first row do: a group whose numbers are all -0.0 sums to -0.0, a +0.0 or numbers that
-- cancel give +0.0, and AVG starts its sum from +0.0 (float8_accum). Under the bins of the exact sum and under sift.agg_exact_float, serial and parallel; each row matches the heap.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE zh (g int, x float8, y float4) WITH (autovacuum_enabled = false);
INSERT INTO zh SELECT 1, '-0', '-0' FROM generate_series(1, 6000);
INSERT INTO zh SELECT 2, CASE WHEN i % 2 = 0 THEN '-0'::float8 ELSE 0 END, CASE WHEN i % 2 = 0 THEN '-0'::float4 ELSE 0 END FROM generate_series(1, 6000) i;
INSERT INTO zh SELECT 3, v, v FROM generate_series(1, 5999) i, LATERAL (SELECT CASE i % 3 WHEN 0 THEN '-0'::float8 WHEN 1 THEN 1.5 ELSE -1.5 END AS v) s;
INSERT INTO zh SELECT 4, NULL, NULL FROM generate_series(1, 10);
INSERT INTO zh VALUES (4, '-0', '-0');
CREATE TABLE zt (LIKE zh) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO zt SELECT * FROM zh;
ANALYZE zh, zt;
RESET client_min_messages;
CREATE FUNCTION sums(t text) RETURNS TABLE (g int, sx text, sy text, ax text, ay text, a float8) LANGUAGE plpgsql AS $$
BEGIN
	RETURN QUERY EXECUTE format('SELECT g, sum(x)::text, sum(y)::text, avg(x)::text, avg(y)::text, atan2(sum(x), -1.0) FROM %I GROUP BY g', t);
END $$;
EXPLAIN (COSTS OFF) SELECT g, sum(x), sum(y), avg(x), avg(y) FROM zt GROUP BY g;
SELECT * FROM sums('zt') EXCEPT SELECT * FROM sums('zh');
SELECT * FROM sums('zt') ORDER BY g;
SET sift.agg_exact_float = on;
SELECT * FROM sums('zt') EXCEPT SELECT * FROM sums('zh');
SELECT * FROM sums('zt') ORDER BY g;
RESET sift.agg_exact_float;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT * FROM sums('zt') EXCEPT SELECT * FROM sums('zh');
SET sift.agg_exact_float = on;
SELECT * FROM sums('zt') EXCEPT SELECT * FROM sums('zh');
RESET ALL;
DROP FUNCTION sums(text);
DROP TABLE zh, zt;
