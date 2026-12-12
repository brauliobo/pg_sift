-- SUM, AVG, MIN and MAX of float8 and float4 over NaNs of both signs give the bits the heap gives on a Format 1 sift_table: its leaves hold one NaN, the row the sign of the
-- others, which the aggregate reads from the row (each server build picks the NaN of two its additions keep, so the bits are compared, not listed).
SET client_min_messages = warning;
SET sift.test_create_format1 = on;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE nh (id int, g int, x float8, y float4) WITH (autovacuum_enabled = false);
INSERT INTO nh VALUES (1, 1, '-NaN', '-NaN'), (2, 2, '-NaN', '-NaN'), (3, 2, 'NaN', 'NaN'), (4, 3, 'NaN', 'NaN'), (5, 3, '-NaN', '-NaN'),
	(6, 4, 1, 1), (7, 4, '-NaN', '-NaN'), (8, 5, '-NaN', '-NaN'), (9, 5, 1, 1), (10, 5, 'NaN', 'NaN'), (11, 6, 3, 3), (12, 6, 'NaN', 'NaN');
INSERT INTO nh SELECT i, 7, CASE WHEN i % 7 = 0 THEN '-NaN'::float8 WHEN i % 11 = 0 THEN 'NaN' ELSE i END, CASE WHEN i % 7 = 0 THEN '-NaN'::float4 WHEN i % 11 = 0 THEN 'NaN' ELSE i END
FROM generate_series(100, 20000) i;
CREATE TABLE nt (LIKE nh) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO nt SELECT * FROM nh ORDER BY id;
VACUUM (FREEZE, ANALYZE) nh, nt;
RESET client_min_messages;
SELECT major FROM sift.index_format('nt');
CREATE FUNCTION nan_bits(t text) RETURNS TABLE (g int, bits bytea) LANGUAGE plpgsql AS $$
BEGIN
	RETURN QUERY EXECUTE format('SELECT g, float8send(sum(x)) || float8send(avg(x)) || float8send(min(x)) || float8send(max(x)) || float8send(avg(y)) || float4send(min(y)) || float4send(max(y)) FROM %I GROUP BY g', t);
END $$;
SELECT count(*) AS differ FROM (SELECT * FROM nan_bits('nt') EXCEPT SELECT * FROM nan_bits('nh')) d;
EXPLAIN (COSTS OFF) SELECT g, float8send(sum(x)) || float8send(avg(x)) || float8send(min(x)) || float8send(max(x)) || float8send(avg(y)) || float4send(min(y)) || float4send(max(y)) FROM nt GROUP BY g;
SELECT float8send(x), float4send(y) FROM nt WHERE id = 1;
RESET ALL;
DROP FUNCTION nan_bits(text);
DROP TABLE nh, nt;
