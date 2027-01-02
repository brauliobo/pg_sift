-- DELETE of rows that wait in the slabs of many partitions, taken in turn: a row is looked up in its own slab, not in that of every partition.
\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
CREATE TABLE waiting (k bigint, id int, v int, PRIMARY KEY (k, id)) USING sift_table;
SELECT 'split', sift._test_f2_split_many('waiting', 1, NULL, 99, 100) > 0;
INSERT INTO waiting SELECT (1 + g % 100) * 100 - 50, g, g FROM generate_series(1, 6000) g;
CREATE FUNCTION pages_a_row(statement text) RETURNS numeric LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || statement INTO plan;
	RETURN ((plan -> 0 -> 'Plan' ->> 'Shared Hit Blocks')::numeric + (plan -> 0 -> 'Plan' ->> 'Shared Read Blocks')::numeric)
		/ (plan -> 0 -> 'Plan' -> 'Plans' -> 0 ->> 'Actual Rows')::numeric;
END $$;
SELECT pages_a_row('DELETE FROM waiting WHERE id % 2 = 0') AS pages \gset d_
SELECT 'delete reads few pages a row', CASE WHEN :d_pages < 30 THEN 't' ELSE :'d_pages' END;
SELECT 'left', count(*), sum(v), count(*) FILTER (WHERE id % 2 = 0) FROM waiting;
SET sift.backend_cache_kb = '1MB';
SELECT pages_a_row('UPDATE waiting SET v = v + 1 WHERE id % 4 = 1') AS pages \gset u_
SELECT 'update reads few pages a row', CASE WHEN :u_pages < 60 THEN 't' ELSE :'u_pages' END;
SELECT 'left', count(*), sum(v) FROM waiting;
SELECT 'problems', count(*) FROM sift.check('waiting');
DROP TABLE waiting;
DROP FUNCTION pages_a_row(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
