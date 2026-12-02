-- The option buckets of a sift_col index of format major 2: the element cubes of the leaves it names count the values of each cell in five bins (< c0, = c0, between, = c1, > c1), so that
-- count(*) FILTER (WHERE value >= c1) and the other comparisons with a cut, IS [NOT] NULL and count(value) read the cubes. Every query is run with the node and without it (sift.enable_agg)
-- and the answers compared; the second word says granules came from the cubes (preagg) or none did (scan).
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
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

CREATE FUNCTION preagg_granules(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE l text;
		n int := 0;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) ' || q LOOP
		n := n + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0);
	END LOOP;
	RETURN n;
EXCEPTION WHEN OTHERS THEN
	RETURN 0;
END $$;

CREATE FUNCTION same(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text; n int;
BEGIN
	SET LOCAL sift.enable_agg = on;
	a := answer(q);
	n := preagg_granules(q);
	SET LOCAL sift.enable_agg = off;
	b := answer(q);
	RETURN (CASE WHEN a IS DISTINCT FROM b THEN 'DIFFERENT' ELSE 'same' END) || ' ' || (CASE WHEN n > 0 THEN 'preagg' ELSE 'scan' END) || ' ' || (CASE WHEN a LIKE 'error %' THEN a ELSE 'ok' END);
END $$;

-- B-01. The options: what the syntax refuses, and a name that is no element leaf, which is left out
CREATE TABLE bo (id int PRIMARY KEY, metrics jsonb);
CREATE INDEX bo_bad ON bo USING sift_col (id, metrics) WITH (paths = 'metrics.* float8', buckets = 'metrics.*: [8, 6]');
CREATE INDEX bo_bad ON bo USING sift_col (id, metrics) WITH (paths = 'metrics.* float8', buckets = 'metrics.*: [6, 8');
CREATE INDEX bo_bad ON bo USING sift_col (id, metrics) WITH (paths = 'metrics.* float8', buckets = 'metrics.*: [6, Infinity]');
CREATE INDEX bo_bad ON bo USING sift_col (id, metrics) WITH (paths = 'metrics.* float8', buckets = 'metrics.* [6, 8]');
CREATE INDEX bo_ok ON bo USING sift_col (id, metrics) WITH (paths = 'metrics.* float8', buckets = 'other.*: [6, 8]');
ALTER INDEX bo_ok SET (buckets = 'metrics.*: [6.0, 8.0]; items[].weight: [1, 5]');
SELECT reloptions FROM pg_class WHERE relname = 'bo_ok';
DROP TABLE bo;

-- B-02. A map of float8 values with the cuts among them, JSON nulls, documents of no members and NULL documents
CREATE TABLE bm (id int PRIMARY KEY, g int, metrics jsonb) WITH (autovacuum_enabled = false);
INSERT INTO bm SELECT i, i % 5,
	CASE i % 11
		WHEN 0 THEN NULL
		WHEN 1 THEN '{}'
		WHEN 2 THEN '{"score": null, "lat": 6.0}'
		WHEN 3 THEN '{"score": 6.0, "lat": 8.0}'
		WHEN 4 THEN '{"score": 8.0, "lat": -0.0}'
		ELSE jsonb_build_object('score', (i % 23) * 0.5, 'lat', (i % 17) - 4.5)
	END
FROM generate_series(1, 12000) i;
CREATE INDEX bm_col ON bm USING sift_col (id, g, metrics) WITH (paths = 'metrics.* float8', buckets = 'metrics.*: [6.0, 8.0]');
VACUUM bm;
ANALYZE bm;

SELECT m.key, count(*) AS n, count(*) FILTER (WHERE m.value::float8 >= 8) AS ge_c1, count(*) FILTER (WHERE m.value::float8 <= 6) AS le_c0,
	count(*) FILTER (WHERE m.value::float8 > 6 AND m.value::float8 < 8) AS mid, count(*) FILTER (WHERE m.value::float8 = 6) AS eq_c0,
	count(*) FILTER (WHERE m.value::float8 = 8) AS eq_c1, count(*) FILTER (WHERE m.value IS NULL) AS nul
FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1 ORDER BY 1;

SELECT q, same(q) FROM unnest(ARRAY[
	'SELECT m.key, count(*) FILTER (WHERE m.value::float8 >= 8.0) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1',
	'SELECT m.key, count(*) FILTER (WHERE m.value::float8 > 8) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1',
	'SELECT m.key, count(*) FILTER (WHERE m.value::float8 < 6) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1',
	'SELECT m.key, count(*) FILTER (WHERE m.value::float8 <= 6) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1',
	'SELECT m.key, count(*) FILTER (WHERE m.value::float8 = 6), count(*) FILTER (WHERE m.value::float8 = 8) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1',
	'SELECT m.key, count(*) FILTER (WHERE m.value::float8 <> 6) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1',
	'SELECT m.key, count(*) FILTER (WHERE m.value::float8 > 6 AND m.value::float8 < 8) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1',
	'SELECT m.key, count(*) FILTER (WHERE m.value::float8 < 6 OR m.value::float8 > 8) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1',
	'SELECT m.key, count(*) FILTER (WHERE m.value::float8 IS NULL), count(*) FILTER (WHERE m.value::float8 IS NOT NULL) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1',
	'SELECT m.key, count(m.value::float8) FILTER (WHERE m.value::float8 >= 6), count(m.value::float8) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1',
	'SELECT m.key, count(*), sum(m.value::float8), min(m.value::float8), max(m.value::float8), count(*) FILTER (WHERE m.value::float8 >= 8) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1',
	'SELECT count(*) FILTER (WHERE m.value::float8 >= 8 AND m.key = ''score''), count(*) FILTER (WHERE m.key = ''lat'') FROM bm, jsonb_each_text(bm.metrics) m',
	'SELECT m.key, count(*) FILTER (WHERE (m.value)::float8 >= 8) FROM bm, jsonb_each(bm.metrics) m GROUP BY 1',
	'SELECT m.key, count(*) FILTER (WHERE m.value::float8 >= 7) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1',
	'SELECT m.key, sum(m.value::float8) FILTER (WHERE m.value::float8 >= 8) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1',
	'SELECT m.key, count(*) FILTER (WHERE m.value::float8 IN (6, 8)) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1',
	'SELECT m.value::float8 >= 8, count(*) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1'
]) q;

-- B-03. Values the float8 leaf cannot hold ("NaN", "Infinity" as strings): their granules are read, the others answered
INSERT INTO bm SELECT i, 0, jsonb_build_object('score', CASE WHEN i % 2 = 0 THEN '"NaN"'::jsonb ELSE '"Infinity"'::jsonb END) FROM generate_series(12001, 12100) i;
VACUUM bm;
SELECT same('SELECT m.key, count(*) FILTER (WHERE m.value::float8 >= 8), count(*) FILTER (WHERE m.value::float8 > 6 AND m.value::float8 < 8) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1');

-- B-04. Dirty granules: the granule of deleted and updated rows is read from the rows, before VACUUM and after it, and the clean ones answered from the bins
DELETE FROM bm WHERE id BETWEEN 100 AND 140;
UPDATE bm SET metrics = '{"score": 8.0, "lat": 6.0}' WHERE id BETWEEN 150 AND 160;
SELECT same('SELECT m.key, count(*), count(*) FILTER (WHERE m.value::float8 >= 8), count(*) FILTER (WHERE m.value::float8 <= 6) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1');
VACUUM bm;
SELECT same('SELECT m.key, count(*), count(*) FILTER (WHERE m.value::float8 >= 8), count(*) FILTER (WHERE m.value::float8 <= 6) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1');

-- B-05. Without the option the cubes keep no bins: the same statement reads the granules
ALTER INDEX bm_col RESET (buckets);
REINDEX INDEX bm_col;
SELECT same('SELECT m.key, count(*) FILTER (WHERE m.value::float8 >= 8) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1');
ALTER INDEX bm_col SET (buckets = 'metrics.*: [6.0, 8.0]');
REINDEX INDEX bm_col;
SELECT same('SELECT m.key, count(*) FILTER (WHERE m.value::float8 >= 8) FROM bm, jsonb_each_text(bm.metrics) m GROUP BY 1');

-- B-06. The leaves of a list of objects (by its string dimension) and a map of integers
CREATE TABLE bl (id int PRIMARY KEY, items jsonb, c jsonb) WITH (autovacuum_enabled = false);
INSERT INTO bl SELECT i,
	jsonb_build_array(jsonb_build_object('kind', 'k' || (i % 3), 'weight', (i % 9) * 1.0),
					  jsonb_build_object('kind', 'k' || ((i + 1) % 3), 'weight', CASE WHEN i % 5 = 0 THEN NULL ELSE (i % 7) END)),
	jsonb_build_object('x', i % 9, 'y', i % 4)
FROM generate_series(1, 12000) i;
CREATE INDEX bl_col ON bl USING sift_col (id, items, c) WITH (paths = 'items[]{kind text, weight float8}, c.* int8', buckets = 'items[].weight: [2, 5]; c.*: [2, 5]');
VACUUM bl;
ANALYZE bl;
SELECT q, same(q) FROM unnest(ARRAY[
	'SELECT it.kind, count(*) FILTER (WHERE it.weight > 5), count(it.weight) FILTER (WHERE it.weight <= 2), count(*) FILTER (WHERE it.weight = 2), count(*) FILTER (WHERE it.weight IS NULL), sum(it.weight) FROM bl, jsonb_to_recordset(bl.items) it(kind text, weight float8) GROUP BY 1',
	'SELECT m.key, count(*) FILTER (WHERE m.value::int8 >= 5), count(*) FILTER (WHERE m.value::int8 = 2), count(*) FILTER (WHERE m.value::int8 > 2 AND m.value::int8 < 5) FROM bl, jsonb_each_text(bl.c) m GROUP BY 1',
	'SELECT m.key, count(*) FILTER (WHERE m.value::int8 >= 4) FROM bl, jsonb_each_text(bl.c) m GROUP BY 1'
]) q;

-- B-07. Per-bin COUNT(DISTINCT) on row-level columns (grouped, ungrouped, filtered, dirty granules)
CREATE TABLE bd (id int PRIMARY KEY, entity_id int NOT NULL, group_id int NOT NULL, code text NOT NULL, metrics jsonb) WITH (autovacuum_enabled = false);
INSERT INTO bd SELECT i, (i % 50) + 1, (i % 19) + 1, 'c' || ((i % 19) + 1),
	CASE i % 13
		WHEN 0 THEN NULL
		WHEN 1 THEN '{}'
		WHEN 2 THEN '{"score": null, "lat": 6.0}'
		WHEN 3 THEN '{"score": 6.0, "lat": 8.0}'
		WHEN 4 THEN '{"score": 8.0, "lat": 5.0}'
		ELSE jsonb_build_object('score', (i % 21) * 0.5, 'lat', (i % 15) * 0.75)
	END
FROM generate_series(1, 14000) i;
CREATE INDEX bd_col ON bd USING sift_col (id, entity_id, group_id, code, metrics) WITH (paths = 'metrics.* float8', buckets = 'metrics.*: [6.0, 8.0]');
VACUUM bd;
ANALYZE bd;

SELECT q, same(q) FROM unnest(ARRAY[
	'SELECT m.key, count(DISTINCT entity_id) FROM bd, jsonb_each_text(bd.metrics) m GROUP BY 1',
	'SELECT m.key, count(DISTINCT entity_id) FILTER (WHERE m.value::float8 >= 8.0) FROM bd, jsonb_each_text(bd.metrics) m GROUP BY 1',
	'SELECT m.key, count(DISTINCT entity_id) FILTER (WHERE m.value::float8 < 6.0), count(DISTINCT entity_id) FILTER (WHERE m.value::float8 > 6.0 AND m.value::float8 < 8.0), count(DISTINCT entity_id) FILTER (WHERE m.value::float8 = 6.0) FROM bd, jsonb_each_text(bd.metrics) m GROUP BY 1',
	'SELECT m.key, count(DISTINCT entity_id) FILTER (WHERE m.value::float8 IS NULL), count(DISTINCT entity_id) FILTER (WHERE m.value::float8 IS NOT NULL) FROM bd, jsonb_each_text(bd.metrics) m GROUP BY 1',
	'SELECT m.key, count(DISTINCT group_id) FILTER (WHERE m.value::float8 >= 8.0), count(DISTINCT group_id) FILTER (WHERE m.value::float8 <= 6.0) FROM bd, jsonb_each_text(bd.metrics) m GROUP BY 1',
	'SELECT m.key, count(DISTINCT code) FILTER (WHERE m.value::float8 >= 8.0) FROM bd, jsonb_each_text(bd.metrics) m GROUP BY 1',
	'SELECT count(DISTINCT entity_id) FILTER (WHERE m.value::float8 >= 8.0), count(DISTINCT entity_id) FILTER (WHERE m.value::float8 < 6.0), count(DISTINCT entity_id) FROM bd, jsonb_each_text(bd.metrics) m',
	'SELECT m.key, count(*) FILTER (WHERE m.value::float8 >= 8.0), count(DISTINCT entity_id) FILTER (WHERE m.value::float8 >= 8.0), avg(m.value::float8) FROM bd, jsonb_each_text(bd.metrics) m GROUP BY 1',
	'SELECT m.key, count(DISTINCT entity_id) FILTER (WHERE m.value::float8 >= 7.0) FROM bd, jsonb_each_text(bd.metrics) m GROUP BY 1'
]) q;

DELETE FROM bd WHERE id BETWEEN 100 AND 150;
UPDATE bd SET metrics = '{"score": 9.0, "lat": 2.0}' WHERE id BETWEEN 200 AND 240;
SELECT same('SELECT m.key, count(DISTINCT entity_id) FILTER (WHERE m.value::float8 >= 8.0), count(DISTINCT entity_id) FILTER (WHERE m.value::float8 <= 6.0), count(DISTINCT group_id) FROM bd, jsonb_each_text(bd.metrics) m GROUP BY 1');
VACUUM bd;
SELECT same('SELECT m.key, count(DISTINCT entity_id) FILTER (WHERE m.value::float8 >= 8.0), count(DISTINCT entity_id) FILTER (WHERE m.value::float8 <= 6.0), count(DISTINCT group_id) FROM bd, jsonb_each_text(bd.metrics) m GROUP BY 1');

-- B-08. Scope-v2 map measure bins: Stored summary answers bucket FILTER counts directly with live DML parity
CREATE TABLE bp (member_id int NOT NULL, scope_key int NOT NULL, PRIMARY KEY (member_id, scope_key)) WITH (autovacuum_enabled = false);
INSERT INTO bp SELECT e, (e % 4) + 1 FROM generate_series(1, 50) e;
VACUUM bp;
CREATE TABLE bs (id int PRIMARY KEY, entity_id int NOT NULL, metrics jsonb) WITH (autovacuum_enabled = false);
INSERT INTO bs SELECT i, (i % 50) + 1,
	CASE WHEN i % 11 = 0 THEN jsonb_build_object('lat', (i % 15) * 0.75)
		 ELSE jsonb_build_object('score', (i % 21) * 0.5, 'lat', (i % 15) * 0.75) END
FROM generate_series(1, 14000) i;
CREATE INDEX bs_col ON bs USING sift_col (id, entity_id, metrics)
	WITH (paths = 'metrics.* float8', buckets = 'metrics.*: [6.0, 8.0]', scope = 's1: entity_id -> bp(member_id, scope_key)');
VACUUM bs;
VACUUM bp;
ANALYZE bs;
ANALYZE bp;

CREATE FUNCTION scope_stored(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text; l text; stored bool := false;
BEGIN
	SET LOCAL sift.enable_agg = on;
	a := answer(q);
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) ' || q LOOP
		IF l LIKE '%Scope Source: Stored summary%' THEN stored := true; END IF;
	END LOOP;
	SET LOCAL sift.enable_agg = off;
	b := answer(q);
	RETURN (CASE WHEN a IS DISTINCT FROM b THEN 'DIFFERENT' ELSE 'same' END) || ' ' || (CASE WHEN stored THEN 'stored' ELSE 'fallback' END);
END $$;

SELECT q, scope_stored(q) FROM unnest(ARRAY[
	'SELECT count(*), count(*) FILTER (WHERE (f.metrics->>''score'')::float8 >= 8.0), count(*) FILTER (WHERE (f.metrics->>''score'')::float8 < 6.0), count(*) FILTER (WHERE (f.metrics->>''score'')::float8 > 6.0 AND (f.metrics->>''score'')::float8 < 8.0), count(*) FILTER (WHERE (f.metrics->>''score'')::float8 = 6.0), count(*) FILTER (WHERE (f.metrics->>''score'')::float8 IS NULL) FROM bs f JOIN bp p ON p.member_id = f.entity_id WHERE p.scope_key = 1',
	'SELECT p.scope_key, count(*), count(*) FILTER (WHERE (f.metrics->>''score'')::float8 >= 8.0), count((f.metrics->>''score'')::float8) FILTER (WHERE (f.metrics->>''score'')::float8 <= 6.0) FROM bs f JOIN bp p ON p.member_id = f.entity_id WHERE p.scope_key IN (1, 2, 3) GROUP BY p.scope_key',
	'SELECT count(*) FILTER (WHERE (f.metrics->>''score'')::float8 >= 7.0) FROM bs f JOIN bp p ON p.member_id = f.entity_id WHERE p.scope_key = 1'
]) q;

INSERT INTO bs VALUES (14001, 1, '{"score": 9.5, "lat": 1.0}'), (14002, 1, '{"score": 5.0, "lat": 8.0}');
DELETE FROM bs WHERE id BETWEEN 1 AND 30;
SELECT scope_stored('SELECT count(*), count(*) FILTER (WHERE (f.metrics->>''score'')::float8 >= 8.0), count(*) FILTER (WHERE (f.metrics->>''score'')::float8 < 6.0), count(*) FILTER (WHERE (f.metrics->>''score'')::float8 IS NULL) FROM bs f JOIN bp p ON p.member_id = f.entity_id WHERE p.scope_key = 1');

DROP TABLE bm, bl, bd, bs, bp;
DROP FUNCTION scope_stored(text), same(text), answer(text), preagg_granules(text);
DROP EXTENSION pg_sift;
