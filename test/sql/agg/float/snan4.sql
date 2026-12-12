-- A float4 signaling NaN keeps its bits where the server keeps them: stored and read back, the sum of a group that holds only it, and min and max (avg widens it to a float8 and
-- quiets it, as float4_accum does); the same of a sift_table and of the aggregates of sift_col as of the heap. Rows 1 to 3 are loaded in binary: text input has no signaling NaN.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE sh (g int, y float4) WITH (autovacuum_enabled = false);
COPY sh FROM PROGRAM 'printf ''PGCOPY\012\377\015\012\000\000\000\000\000\000\000\000\000\000\002\000\000\000\004\000\000\000\001\000\000\000\004\177\200\000\001\000\002\000\000\000\004\000\000\000\002\000\000\000\004\377\200\000\005\000\002\000\000\000\004\000\000\000\003\000\000\000\004\177\240\000\000\377\377''' (FORMAT binary);
INSERT INTO sh SELECT 10 + i % 5, i FROM generate_series(1, 20000) i;
CREATE TABLE st (LIKE sh) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO st SELECT * FROM sh;
CREATE TABLE sc (LIKE sh) WITH (autovacuum_enabled = false);
INSERT INTO sc SELECT * FROM sh;
CREATE INDEX ON sc USING sift_col (g, y);
VACUUM (FREEZE, ANALYZE) sh, st, sc;
RESET client_min_messages;
SET max_parallel_workers_per_gather = 0;
SELECT g, float4send(y) FROM sh WHERE g < 10 ORDER BY g;
CREATE FUNCTION snan_bits(t text) RETURNS TABLE (g int, bits bytea) LANGUAGE plpgsql AS $$
BEGIN
	RETURN QUERY EXECUTE format('SELECT g, float4send(sum(y)) || float4send(min(y)) || float4send(max(y)) || float8send(avg(y)) FROM %I GROUP BY g', t);
	RETURN QUERY EXECUTE format('SELECT g, float4send(y) FROM %I WHERE g < 10', t);
END $$;
SELECT t, (SELECT count(*) FROM (SELECT * FROM snan_bits(t) EXCEPT SELECT * FROM snan_bits('sh')) d) AS differ FROM (VALUES ('st'), ('sc')) AS rels(t) ORDER BY t;
EXPLAIN (COSTS OFF) SELECT g, float4send(sum(y)) || float4send(min(y)) || float4send(max(y)) || float8send(avg(y)) FROM st GROUP BY g;
EXPLAIN (COSTS OFF) SELECT g, float4send(sum(y)) || float4send(min(y)) || float4send(max(y)) || float8send(avg(y)) FROM sc GROUP BY g;
RESET ALL;
DROP FUNCTION snan_bits(text);
DROP TABLE sh, st, sc;
