-- ORDER BY a distance LIMIT K over a table with a sift_col index and a GiST index: Sift Ordered Scan prices what it evaluates beyond its native scan, the correlated SubPlan of
-- the output for each row it returns and a qual PostgreSQL's executor runs for each row it decodes, so the GiST KNN scan keeps the query; the rows are those of the plain plan
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE kg_places (id int PRIMARY KEY, lat float8, lng float8, geom point) WITH (autovacuum_enabled = off);
-- 200000 places: PostgreSQL estimates a fixed share of the table inside a box, and below that a bitmap scan and a sort beat the GiST KNN scan
INSERT INTO kg_places SELECT g, (g % 500) / 10.0, (g / 500) / 10.0, point((g % 500) / 10.0, (g / 500) / 10.0) FROM generate_series(1, 200000) g;
CREATE TABLE kg_tags (place_id int, tag text) WITH (autovacuum_enabled = off);
-- tags over the 200000 places: the correlated SubPlan of query 1 scans them for each row it returns, the cost Sift Ordered Scan has to price
INSERT INTO kg_tags SELECT g, 'tag' || g FROM generate_series(1, 200000, 7) g;
CREATE INDEX kg_places_col ON kg_places USING sift_col (id, lat, lng, geom);
CREATE INDEX kg_places_gist ON kg_places USING gist (geom);
VACUUM (FREEZE, ANALYZE) kg_places, kg_tags;

CREATE FUNCTION kg_near(point) RETURNS bool LANGUAGE plpgsql IMMUTABLE COST 1000 AS 'BEGIN RETURN $1[0] >= 0; END';

CREATE FUNCTION kg_plan(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Sift Ordered Scan' THEN RETURN 'sift'; END IF;
		IF l ~ 'Index Scan using kg_places_gist' THEN RETURN 'gist'; END IF;
	END LOOP;
	RETURN 'other';
END $$;

CREATE FUNCTION kg_total(q text) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE p json;
BEGIN
	EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO p;
	RETURN (p -> 0 -> 'Plan' ->> 'Total Cost')::float8;
END $$;

CREATE FUNCTION kg_rows(q text, gist bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('enable_indexscan', gist::text, true);
	PERFORM set_config('enable_bitmapscan', gist::text, true);
	EXECUTE format('SELECT string_agg(t::text, E''\n'' ORDER BY t::text) FROM (%s) t', q) INTO r;
	RETURN r;
END $$;

CREATE TABLE kg_queries (n int, q text);
INSERT INTO kg_queries VALUES
 (1, 'SELECT id, (SELECT tag FROM kg_tags t WHERE t.place_id = p.id) AS tag FROM kg_places p WHERE geom <@ box(point(10, 10), point(12, 12)) ORDER BY geom <-> point(11, 11), id LIMIT 50'),
 (2, 'SELECT id FROM kg_places p WHERE geom <@ box(point(10, 10), point(30, 30)) AND kg_near(geom) ORDER BY geom <-> point(11, 11), id LIMIT 50'),
 (3, 'SELECT id, lat FROM kg_places WHERE lat BETWEEN 10 AND 12 AND lng BETWEEN 10 AND 12 ORDER BY (lat - 11) ^ 2 + (lng - 11) ^ 2, id LIMIT 50');

-- the KNN queries stay on GiST at the default page costs and at a dearer sequential page; the distance over plain columns stays on Sift Ordered Scan
SELECT n, kg_plan(q) AS plan FROM kg_queries ORDER BY n;
SET seq_page_cost = 2;
SELECT n, kg_plan(q) AS plan FROM kg_queries ORDER BY n;
RESET seq_page_cost;
BEGIN;
SELECT n, kg_rows(q, true) = kg_rows(q, false) AS same_rows FROM kg_queries ORDER BY n;
ROLLBACK;

-- the price of the ordered scan follows what its output and its quals cost PostgreSQL's executor
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT kg_plan(q) AS plan, kg_total(q) > kg_total(replace(q, ', (SELECT tag FROM kg_tags t WHERE t.place_id = p.id) AS tag', '')) + 50 * 100 AS subplan_priced FROM kg_queries WHERE n = 1;
SELECT kg_plan(q) AS plan, kg_total(q) > kg_total(replace(q, ' AND kg_near(geom)', '')) + 100000 AS qual_priced FROM kg_queries WHERE n = 2;
RESET enable_indexscan;
RESET enable_bitmapscan;

DROP TABLE kg_queries, kg_places, kg_tags;
DROP FUNCTION kg_plan(text), kg_total(text), kg_rows(text, bool), kg_near(point);
