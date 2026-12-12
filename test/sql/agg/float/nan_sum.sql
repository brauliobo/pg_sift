-- SUM and AVG of float8 and float4 over distinct NaNs give the bits the heap gives: sum keeps the NaN the server's float8pl and float4pl keep, avg the one its
-- float8_accum keeps (each server build picks its own, so the bits are compared, not listed), a lone NaN as it is, in sift_table and in the stored aggregates of sift_col (which serve all but sum(float4)).
SET client_min_messages = warning;
CREATE TABLE nh (id int, g int, x float8, y float4) WITH (autovacuum_enabled = false);
INSERT INTO nh VALUES (1, 1, '-NaN', '-NaN'), (2, 2, '-NaN', '-NaN'), (3, 2, 'NaN', 'NaN'), (4, 3, 'NaN', 'NaN'), (5, 3, '-NaN', '-NaN'),
	(6, 4, 1, 1), (7, 4, '-NaN', '-NaN'), (8, 4, 'NaN', 'NaN'), (9, 5, '-NaN', '-NaN'), (10, 5, 1, 1), (11, 5, 'NaN', 'NaN'), (12, 5, 2, 2),
	(13, 6, 'NaN', 'NaN'), (14, 6, '-NaN', '-NaN'), (15, 6, '-NaN', '-NaN'), (16, 7, 3, 3), (17, 7, 'NaN', 'NaN');
INSERT INTO nh SELECT i, 8, CASE WHEN i % 7 = 0 THEN '-NaN'::float8 WHEN i % 11 = 0 THEN 'NaN' ELSE i END, CASE WHEN i % 7 = 0 THEN '-NaN'::float4 WHEN i % 11 = 0 THEN 'NaN' ELSE i END
FROM generate_series(100, 9000) i;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE nt (LIKE nh) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO nt SELECT * FROM nh ORDER BY id;
CREATE TABLE nc (LIKE nh) WITH (autovacuum_enabled = false);
INSERT INTO nc SELECT * FROM nh ORDER BY id;
CREATE INDEX ON nc USING sift_col (id, g, x, y) WITH (key_order = 'id', preagg = 'cube(g)');
VACUUM (FREEZE, ANALYZE);
VACUUM nc;
RESET client_min_messages;
SET max_parallel_workers_per_gather = 0;
CREATE FUNCTION nan_bits(t text) RETURNS TABLE (g int, agg text, bits bytea) LANGUAGE plpgsql AS $$
BEGIN
	RETURN QUERY EXECUTE format('SELECT g, ''sum, avg'', float8send(sum(x)) || float8send(avg(x)) || float8send(avg(y)) FROM %I GROUP BY g', t);
	RETURN QUERY EXECUTE format('SELECT g, ''sum4'', float4send(sum(y)) FROM %I GROUP BY g', t);
END $$;
SELECT t, (SELECT count(*) FROM (SELECT * FROM nan_bits(t) EXCEPT SELECT * FROM nan_bits('nh')) d) AS differ FROM (VALUES ('nt'), ('nc')) AS rels(t) ORDER BY t;
EXPLAIN (COSTS OFF) SELECT g, float8send(sum(x)) || float8send(avg(x)) || float8send(avg(y)) FROM nt GROUP BY g;
EXPLAIN (COSTS OFF) SELECT g, float4send(sum(y)) FROM nt GROUP BY g;
EXPLAIN (COSTS OFF) SELECT g, float8send(sum(x)) || float8send(avg(x)) || float8send(avg(y)) FROM nc GROUP BY g;
EXPLAIN (COSTS OFF) SELECT g, float4send(sum(y)) FROM nc GROUP BY g;
CREATE FUNCTION preagg_granules(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE l text;
		n int := 0;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) ' || q LOOP
		n := n + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0);
	END LOOP;
	RETURN n;
END $$;
SELECT preagg_granules('SELECT g, float8send(sum(x)) || float8send(avg(x)) || float8send(avg(y)) FROM nc GROUP BY g') > 0 AS from_cubes;
SET sift.agg_exact_float = on;
SELECT t, (SELECT count(*) FROM (SELECT * FROM nan_bits(t) EXCEPT SELECT * FROM nan_bits('nh')) d) AS differ FROM (VALUES ('nt'), ('nc')) AS rels(t) ORDER BY t;
RESET ALL;
DROP FUNCTION nan_bits(text), preagg_granules(text);
DROP TABLE nh, nt, nc;
