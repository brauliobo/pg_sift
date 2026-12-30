-- A type can have comparison operators and no default B-tree operator class (xid, point, circle), or no equality at all (json). A filter or a join on such a column beside an index
-- is no error: the planner finds no order for the type and leaves the filter to the executor.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;

CREATE TABLE facts (id int, grp int, n int8, x xid, p point, c circle, j json, b bit(8), items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, i % 7, i, (i % 50)::text::xid, point(i % 9, 1), circle(point(i % 9, 1), i % 4), json_build_object('k', i % 5), (i % 256)::bit(8), jsonb_build_array(jsonb_build_object('k', i % 5))
	FROM generate_series(1, 5000) i;
CREATE TABLE dims (grp int PRIMARY KEY, dx xid, dp point);
INSERT INTO dims SELECT i, i::text::xid, point(i, 1) FROM generate_series(0, 6) i;
CREATE TABLE heap AS SELECT * FROM facts;
CREATE INDEX facts_c ON facts USING sift_col (id, grp, n, items);
VACUUM (ANALYZE) facts, dims;

CREATE TABLE filters (n int, f text);
INSERT INTO filters VALUES (1, 'x = ''7'''), (2, 'x <> ''7'''), (3, 'x IN (''7'', ''8'')'), (4, 'p ~= point(3, 1)'), (5, 'p <@ circle(point(3, 1), 2)'), (6, 'c && circle(point(3, 1), 1)'), (7, 'c > circle(point(0, 0), 2)'),
	(8, 'j ->> ''k'' = ''3'''), (9, 'b = B''00000111'''), (10, 'x = ''7'' OR n < 10'), (11, 'x = ANY (ARRAY[''7'', ''9'']::xid[]) AND grp = 2'), (12, 'NOT (p ~= point(3, 1))'),
	(13, 'EXISTS (SELECT 1 FROM dims d WHERE dx = x)'), (14, 'grp IN (SELECT d.grp FROM dims d WHERE dp ~= p)');
CREATE FUNCTION same(f text, OUT same boolean, OUT error text) LANGUAGE plpgsql AS $$
DECLARE a text; b text; q text;
BEGIN
	same := true;
	FOREACH q IN ARRAY ARRAY['SELECT count(*), sum(n) FROM %1$s f WHERE %2$s', 'SELECT grp, count(*), sum(n), max(n) FROM %1$s f WHERE %2$s GROUP BY grp', 'SELECT f.grp, sum(n) FROM %1$s f JOIN dims d USING (grp) WHERE %2$s GROUP BY 1',
		'SELECT grp, sum(n) FILTER (WHERE %2$s) FROM %1$s f GROUP BY grp', 'SELECT e ->> ''k'', count(*) FROM %1$s f, jsonb_array_elements(items) e WHERE %2$s GROUP BY 1', 'SELECT sum(s) FROM (SELECT grp, sum(n) AS s FROM %1$s f WHERE %2$s GROUP BY grp) g'] LOOP
		EXECUTE format('SELECT string_agg(r::text, '' '' ORDER BY r::text) FROM (' || q || ') r', 'facts', f) INTO a;
		EXECUTE format('SELECT string_agg(r::text, '' '' ORDER BY r::text) FROM (' || q || ') r', 'heap', f) INTO b;
		same := same AND a IS NOT DISTINCT FROM b;
	END LOOP;
EXCEPTION WHEN OTHERS THEN
	same := NULL;
	error := sqlerrm;
END $$;
SELECT f.n, r.* FROM filters f, same(f.f) r ORDER BY f.n;

DROP FUNCTION same;
DROP TABLE facts, dims, heap, filters;
DROP EXTENSION pg_sift;
