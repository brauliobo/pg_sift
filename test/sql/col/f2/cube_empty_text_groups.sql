-- A stored cube over a text column that holds only empty strings, or only NULL, has a dictionary without a byte, or none. Both are normal groups: every answer is the heap's.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;

CREATE FUNCTION fill(t regclass) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE format($q$ INSERT INTO %s SELECT i, '', NULL, CASE i %% 3 WHEN 0 THEN '' WHEN 1 THEN NULL ELSE 'x' END, i,
		CASE i %% 3 WHEN 0 THEN '[{"k":""},{"k":""}]' WHEN 1 THEN '[{"k":null},{}]' ELSE '[]' END::jsonb FROM generate_series(1, 6000) i $q$, t);
END $$;
CREATE TABLE cubed (id int, only_empty text, only_null text, mixed text, n int8, items jsonb) WITH (autovacuum_enabled = false);
CREATE TABLE heap (LIKE cubed) WITH (autovacuum_enabled = false);
SELECT fill('cubed'), fill('heap');
CREATE INDEX cubed_c ON cubed USING sift_col (id, only_empty, only_null, mixed, n, items) WITH (preagg = 'cube(only_empty: n; only_null: n; mixed: n)');
VACUUM (ANALYZE) cubed;

CREATE TABLE statements (n int, q text);
INSERT INTO statements VALUES
	(1, 'SELECT only_empty, count(*), sum(n) FROM %s GROUP BY 1'),
	(2, 'SELECT only_null, count(*), sum(n) FROM %s GROUP BY 1'),
	(3, 'SELECT mixed, count(*), sum(n) FROM %s GROUP BY 1'),
	(4, 'SELECT count(*), sum(n), count(DISTINCT only_empty), count(DISTINCT only_null), count(DISTINCT mixed) FROM %s'),
	(5, 'SELECT only_empty, sum(n) FROM %s WHERE only_empty = '''' GROUP BY 1'),
	(6, 'SELECT mixed, sum(n) FROM %s WHERE mixed IN ('''', ''x'') GROUP BY 1'),
	(7, 'SELECT sum(n) FROM %s WHERE only_null IS NULL AND mixed = '''''),
	(8, 'SELECT only_empty || ''!'', sum(n) FILTER (WHERE mixed = '''') FROM %s GROUP BY 1'),
	(9, 'SELECT max(s), count(*) FROM (SELECT only_empty, mixed, sum(n) AS s FROM %s GROUP BY 1, 2) g'),
	(10, 'SELECT e ->> ''k'', count(*), sum(n) FROM %s, jsonb_array_elements(items) e GROUP BY 1'),
	(11, 'SELECT count(DISTINCT id) FROM %s, jsonb_array_elements(items) e WHERE e ->> ''k'' = ''''');
CREATE FUNCTION same(q text, OUT same boolean, OUT error text) LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	EXECUTE format('SELECT string_agg(r::text, '' '' ORDER BY r::text) FROM (' || q || ') r', 'cubed') INTO a;
	EXECUTE format('SELECT string_agg(r::text, '' '' ORDER BY r::text) FROM (' || q || ') r', 'heap') INTO b;
	same := a = b;
EXCEPTION WHEN OTHERS THEN
	error := sqlerrm;
END $$;
SELECT s.n, r.* FROM statements s, same(s.q) r ORDER BY s.n;
-- the same after rows were written and deleted beside the cube
INSERT INTO cubed SELECT * FROM heap WHERE id <= 30;
INSERT INTO heap SELECT * FROM heap WHERE id <= 30;
DELETE FROM cubed WHERE id % 7 = 0;
DELETE FROM heap WHERE id % 7 = 0;
SELECT s.n, r.* FROM statements s, same(s.q) r ORDER BY s.n;
SET enable_seqscan = off;
EXPLAIN (COSTS OFF) SELECT only_empty, count(*), sum(n) FROM cubed GROUP BY 1;

DROP TABLE cubed, heap, statements;
DROP FUNCTION fill, same;
DROP EXTENSION pg_sift;
