-- A kept order of the write buffer's rows (col/f1/scan/gmem.c) that the rows appended since extend past the bound of a kept order (16 MiB): the read that extended it holds it
-- to the end and the order leaves the cache, freed with the read. 320k rows make an order under the bound (about 32 bytes a row), 260k more appended inside its range take it past it.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = on;
SET enable_indexscan = off; SET enable_indexonlyscan = off; SET enable_bitmapscan = off;
SET sift.async_maintenance = off;
SET sift.backend_cache_kb = '64MB';
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;

CREATE TABLE t (id int, k int);
CREATE INDEX t_ix ON t USING sift_col (id, k) WITH (order_array_columns = 'k', write_buffer_limit = 1048576);
CREATE TABLE p (id int, k int);
-- 320k rows: an order of about 10 MiB, under the bound of 16 MiB a kept order has
INSERT INTO t SELECT i, (i::bigint * 7919 % 200003)::int FROM generate_series(1, 320000) i;
INSERT INTO p SELECT * FROM t;
ANALYZE t;
ANALYZE p;
CREATE TABLE last_stats AS SELECT * FROM sift._test_col_gkept_stats();
CREATE FUNCTION moves(what text) RETURNS TABLE (step text, extended bigint, made bigint, dropped bigint) LANGUAGE plpgsql AS $$
DECLARE s record; l record;
BEGIN
	SELECT * INTO s FROM sift._test_col_gkept_stats();
	SELECT * INTO l FROM last_stats;
	UPDATE last_stats SET hits = s.hits, extends = s.extends, builds = s.builds, drops = s.drops;
	RETURN QUERY SELECT $1, s.extends - l.extends, s.builds - l.builds, s.drops - l.drops;
END $$;
CREATE FUNCTION same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	EXECUTE format('SELECT string_agg(k || '':'' || id, '','') FROM (%s) s', replace(q, '@', 't')) INTO a;
	EXECUTE format('SELECT string_agg(k || '':'' || id, '','') FROM (%s) s', replace(q, '@', 'p')) INTO b;
	RETURN a = b;
END $$;

SELECT same('SELECT k, id FROM @ ORDER BY k, id LIMIT 50') AS first_read;
SELECT step, made > 0 AS made FROM moves('made');
SELECT same('SELECT k, id FROM @ ORDER BY k, id LIMIT 50 OFFSET 1000') AS kept_read;

-- inside the range the order was cut for: extended, past the bound, dropped by the read that holds it
-- 260k more: the extended order passes the bound (the extension takes at most twice the rows the order was cut for)
INSERT INTO t SELECT 400000 + i, (i::bigint * 104729 % 200003)::int FROM generate_series(1, 260000) i;
INSERT INTO p SELECT * FROM t WHERE id > 400000;
SELECT same('SELECT k, id FROM @ ORDER BY k, id LIMIT 50 OFFSET 2000') AS extended_read;
SELECT step, extended, dropped > 0 AS dropped FROM moves('extended past the bound');
-- the next read makes the order again: none was kept
SELECT same('SELECT k, id FROM @ ORDER BY k DESC, id LIMIT 50') AS read_after;
SELECT step, made > 0 AS made FROM moves('made again');

DROP FUNCTION moves(text), same(text);
DROP TABLE t, p, last_stats;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
