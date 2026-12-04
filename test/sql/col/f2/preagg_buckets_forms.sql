-- The bins of the option buckets (col/f2/preagg/elem.c) on a map of float4 values, and the forms of a bucket count the cubes answer (col/f2/agg/map_preagg.c bin_pred,
-- col/f2/agg/two_preagg.c, agg/unnest/cells.c): a float4 measure compared with a float8 cut, count(CASE WHEN .. THEN 1 END) and sum(CASE WHEN .. THEN 1 ELSE 0 END) of the
-- per-fact values, and a sum over no rows, which is NULL. Every query runs with the node and without it (sift.enable_agg): the first word compares the answers, the second says
-- granules came from the cubes (preagg) or none did (scan).
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
SET seq_page_cost = 10000;
SET random_page_cost = 10000;

CREATE FUNCTION answer(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO r;
	RETURN r;
EXCEPTION WHEN OTHERS THEN
	RETURN 'error ' || SQLSTATE || ' ' || SQLERRM;
END $$;

CREATE FUNCTION cube_granules(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE l text;
		n int := 0;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) ' || q LOOP
		n := n + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, substring(l from 'Pre-Aggregated Granules: (\d+)')::int, 0);
	END LOOP;
	RETURN n;
END $$;

CREATE FUNCTION same(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text; n int;
BEGIN
	SET LOCAL sift.enable_agg = on;
	a := answer(q);
	n := cube_granules(q);
	SET LOCAL sift.enable_agg = off;
	b := answer(q);
	RETURN (CASE WHEN a IS DISTINCT FROM b THEN 'DIFFERENT' ELSE 'same' END) || ' ' || (CASE WHEN n > 0 THEN 'preagg' ELSE 'scan' END) || ' ' || (CASE WHEN a LIKE 'error %' THEN a ELSE 'ok' END);
END $$;

-- F-01. A list of objects with a float4 leaf and the cuts among its values (5.5 and 0.1, which no float4 holds): the element cubes count its values in bins, compared with float8
-- constants as PostgreSQL compares a float4 with them
CREATE TABLE fl (id int PRIMARY KEY, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO fl SELECT i,
	jsonb_build_array(jsonb_build_object('kind', 'k' || (i % 3), 'weight', (i % 9) * 1.0, 'small', (i % 3) * 0.1),
					  jsonb_build_object('kind', 'k' || ((i + 1) % 3), 'weight', CASE WHEN i % 5 = 0 THEN NULL ELSE (i % 7) + 0.5 END, 'small', 0.1))
FROM generate_series(1, 12000) i;
CREATE INDEX fl_col ON fl USING sift_col (id, items) WITH (paths = 'items[]{kind text, weight float4}', buckets = 'items[].weight: [2, 5.5]');
CREATE INDEX fl_small_col ON fl USING sift_col (id, items) WITH (paths = 'items[]{kind text, small float4}', buckets = 'items[].small: [0, 0.1]');
VACUUM fl;
ANALYZE fl;

SELECT q, same(q) FROM unnest(ARRAY[
	'SELECT it.kind, count(*) FILTER (WHERE it.weight > 5.5), count(*) FILTER (WHERE it.weight = 2), count(*) FILTER (WHERE it.weight IS NULL), count(it.weight) FILTER (WHERE it.weight <= 5.5) FROM fl, jsonb_to_recordset(fl.items) it(kind text, weight float4) GROUP BY 1',
	'SELECT it.kind, count(*) FILTER (WHERE it.weight > 2 AND it.weight < 5.5) FROM fl, jsonb_to_recordset(fl.items) it(kind text, weight float4) GROUP BY 1',
	'SELECT it.kind, count(*) FILTER (WHERE it.weight >= 3) FROM fl, jsonb_to_recordset(fl.items) it(kind text, weight float4) GROUP BY 1'
]) q;
DROP INDEX fl_col;
SELECT q, same(q) FROM unnest(ARRAY[
	'SELECT it.kind, count(*) FILTER (WHERE it.small > 0.1), count(*) FILTER (WHERE it.small = 0.1), count(*) FILTER (WHERE it.small = 0) FROM fl, jsonb_to_recordset(fl.items) it(kind text, small float4) GROUP BY 1'
]) q;

-- F-02. Two levels over a map of float8 values: a bucket count written as a CASE of the per-fact mean, and a sum of it over the facts of no row
CREATE TABLE fm (id int PRIMARY KEY, entity_id int NOT NULL, metrics jsonb) WITH (autovacuum_enabled = false);
INSERT INTO fm SELECT i, (i % 45) + 1,
	CASE i % 13
		WHEN 0 THEN NULL
		WHEN 1 THEN '{}'
		WHEN 2 THEN '{"score": null, "lat": 6.0}'
		WHEN 3 THEN '{"score": 6.0, "lat": 8.0}'
		ELSE jsonb_build_object('score', (i % 21) * 0.5, 'lat', (i % 15) * 0.75)
	END
FROM generate_series(1, 16000) i;
CREATE INDEX fm_col ON fm USING sift_col (id, entity_id, metrics) WITH (paths = 'metrics.* float8', buckets = 'metrics.*: [6.0, 8.0]');
VACUUM fm;
ANALYZE fm;

SELECT q, same(q) FROM unnest(ARRAY[
	'SELECT metric, count(CASE WHEN val >= 8.0 THEN 1 END), count(CASE WHEN val < 6.0 THEN true END), count(*) FILTER (WHERE val = 6.0) FROM (SELECT f.id, m.key AS metric, avg(m.value::float8) AS val FROM fm f, jsonb_each_text(f.metrics) m GROUP BY f.id, m.key) s GROUP BY metric',
	'SELECT metric, sum(CASE WHEN val >= 8.0 THEN 1 ELSE 0 END), sum(CASE WHEN val > 6.0 AND val < 8.0 THEN 1 ELSE 0 END), sum(CASE WHEN val IS NULL THEN 1 ELSE 0 END) FROM (SELECT f.id, m.key AS metric, avg(m.value::float8) AS val FROM fm f, jsonb_each_text(f.metrics) m GROUP BY f.id, m.key) s GROUP BY metric',
	'SELECT sum(CASE WHEN val >= 8.0 THEN 1 ELSE 0 END), count(CASE WHEN val <= 6.0 THEN 1 END) FROM (SELECT f.id, m.key AS metric, avg(m.value::float8) AS val FROM fm f, jsonb_each_text(f.metrics) m GROUP BY f.id, m.key) s',
	'SELECT sum(CASE WHEN val >= 8.0 THEN 1 ELSE 0 END), count(CASE WHEN val <= 6.0 THEN 1 END) FROM (SELECT f.id, m.key AS metric, avg(m.value::float8) AS val FROM fm f, jsonb_each_text(f.metrics) m WHERE f.id < 0 GROUP BY f.id, m.key) s',
	'SELECT metric, sum(CASE WHEN val >= 7.0 THEN 1 ELSE 0 END) FROM (SELECT f.id, m.key AS metric, avg(m.value::float8) AS val FROM fm f, jsonb_each_text(f.metrics) m GROUP BY f.id, m.key) s GROUP BY metric',
	'SELECT metric, sum(CASE WHEN val >= 8.0 THEN 2 ELSE 0 END) FROM (SELECT f.id, m.key AS metric, avg(m.value::float8) AS val FROM fm f, jsonb_each_text(f.metrics) m GROUP BY f.id, m.key) s GROUP BY metric'
]) q;

DROP TABLE fl, fm;
DROP FUNCTION same(text), answer(text), cube_granules(text);
