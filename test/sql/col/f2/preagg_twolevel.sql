-- Two-level post-cube re-aggregation over Format 2 per-fact element cubes (both JSONB maps and JSONB lists):
-- clean granules answer outer aggregates directly from stored element/list cubes (including per-fact AVG, SUM, MIN, MAX,
-- fact/element counts, bucket FILTER counts, and COUNT(DISTINCT)), while dirty/L0 granules fall back and merge cleanly.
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

CREATE FUNCTION two_preagg_granules(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE l text;
		n int := 0;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) ' || q LOOP
		n := n + coalesce(substring(l from 'Pre-Aggregated Granules: (\d+)')::int, 0);
	END LOOP;
	RETURN n;
END $$;

CREATE FUNCTION same(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text; n int;
BEGIN
	SET LOCAL sift.enable_agg = on;
	a := answer(q);
	n := two_preagg_granules(q);
	SET LOCAL sift.enable_agg = off;
	b := answer(q);
	RETURN (CASE WHEN a IS DISTINCT FROM b THEN 'DIFFERENT' ELSE 'same' END) || ' ' || (CASE WHEN n > 0 THEN 'preagg' ELSE 'scan' END) || ' ' || (CASE WHEN a LIKE 'error %' THEN a ELSE 'ok' END);
END $$;

-- T-01. Two-level over JSONB map (metrics.*): per-fact stats, bucket FILTER counts, COUNT(DISTINCT id/entity_id/code)
CREATE TABLE facts_m (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	code text NOT NULL,
	dim1_id int NOT NULL,
	metrics jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO facts_m SELECT i, (i % 45) + 1, 'c' || ((i % 17) + 1), i % 5,
	CASE i % 13
		WHEN 0 THEN NULL
		WHEN 1 THEN '{}'
		WHEN 2 THEN '{"score": null, "lat": 6.0}'
		WHEN 3 THEN '{"score": 6.0, "lat": 8.0}'
		WHEN 4 THEN '{"score": 8.0, "lat": 5.0}'
		ELSE jsonb_build_object('score', (i % 21) * 0.5, 'lat', (i % 15) * 0.75)
	END
FROM generate_series(1, 16000) i;

CREATE INDEX facts_m_col ON facts_m USING sift_col (id, entity_id, code, dim1_id, metrics)
	WITH (paths = 'metrics.* float8', buckets = 'metrics.*: [6.0, 8.0]');
VACUUM facts_m;
ANALYZE facts_m;

SELECT q, same(q) FROM unnest(ARRAY[
	'SELECT metric, count(*), count(DISTINCT id), count(val), round(avg(val)::numeric, 6), round(sum(val)::numeric, 6), min(val), max(val) FROM (SELECT f.id, m.key AS metric, avg(m.value::float8) AS val FROM facts_m f, jsonb_each_text(f.metrics) m GROUP BY f.id, m.key) s GROUP BY metric',
	'SELECT metric, count(*) FILTER (WHERE val >= 8.0), count(*) FILTER (WHERE val < 6.0), count(*) FILTER (WHERE val > 6.0 AND val < 8.0), count(*) FILTER (WHERE val = 6.0), count(*) FILTER (WHERE val = 8.0), count(*) FILTER (WHERE val IS NULL), count(val) FILTER (WHERE val >= 6.0) FROM (SELECT f.id, m.key AS metric, avg(m.value::float8) AS val FROM facts_m f, jsonb_each_text(f.metrics) m GROUP BY f.id, m.key) s GROUP BY metric',
	'SELECT metric, count(DISTINCT id) FILTER (WHERE val >= 8.0), count(DISTINCT entity_id), count(DISTINCT entity_id) FILTER (WHERE val >= 8.0), count(DISTINCT dim1_id) FILTER (WHERE val < 6.0) FROM (SELECT f.id, f.entity_id, f.dim1_id, m.key AS metric, avg(m.value::float8) AS val FROM facts_m f, jsonb_each_text(f.metrics) m GROUP BY f.id, f.entity_id, f.dim1_id, m.key) s GROUP BY metric',
	'SELECT metric, count(DISTINCT code) FILTER (WHERE val < 6.0) FROM (SELECT f.id, f.code, m.key AS metric, avg(m.value::float8) AS val FROM facts_m f, jsonb_each_text(f.metrics) m GROUP BY f.id, f.code, m.key) s GROUP BY metric',
	'SELECT count(*), round(avg(val)::numeric, 6), count(*) FILTER (WHERE val >= 8.0), count(DISTINCT entity_id) FILTER (WHERE val >= 8.0) FROM (SELECT f.id, f.entity_id, m.key AS metric, avg(m.value::float8) AS val FROM facts_m f, jsonb_each_text(f.metrics) m GROUP BY f.id, f.entity_id, m.key) s',
	'SELECT metric, count(*), round(avg(val)::numeric, 6) FROM (SELECT f.id, m.key AS metric, avg(m.value::float8) AS val FROM facts_m f, jsonb_each_text(f.metrics) m WHERE m.key = ''score'' GROUP BY f.id, m.key) s GROUP BY metric',
	'SELECT metric, count(*) FILTER (WHERE val >= 7.0) FROM (SELECT f.id, m.key AS metric, avg(m.value::float8) AS val FROM facts_m f, jsonb_each_text(f.metrics) m GROUP BY f.id, m.key) s GROUP BY metric'
]) q;

-- T-02. Two-level over JSONB list (items[] with multiple elements per (fact, kind), NULL values, empty arrays)
CREATE TABLE facts_l (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	items jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO facts_l SELECT i, (i % 45) + 1,
	CASE i % 11
		WHEN 0 THEN NULL
		WHEN 1 THEN '[]'::jsonb
		ELSE jsonb_build_array(
			jsonb_build_object('kind', 'k' || (i % 3), 'val', CASE WHEN i % 9 = 0 THEN NULL ELSE (i % 10)::float8 END),
			jsonb_build_object('kind', 'k' || (i % 3), 'val', CASE WHEN i % 7 = 0 THEN NULL ELSE ((i + 4) % 10)::float8 END),
			jsonb_build_object('kind', 'k' || ((i + 1) % 3), 'val', ((i + 2) % 10)::float8)
		)
	END
FROM generate_series(1, 20000) i;

CREATE INDEX facts_l_col ON facts_l USING sift_col (id, entity_id, items)
	WITH (paths = 'items[]{kind text, val float8}', buckets = 'items[].val: [4.0, 7.0]');
VACUUM facts_l;
ANALYZE facts_l;

SELECT q, same(q) FROM unnest(ARRAY[
	'SELECT kind, count(*), count(DISTINCT id), count(favg), round(avg(favg)::numeric, 6), round(sum(favg)::numeric, 6), min(favg), max(favg) FROM (SELECT f.id, it.kind, avg(it.val) AS favg FROM facts_l f, jsonb_to_recordset(f.items) it(kind text, val float8) GROUP BY f.id, it.kind) s GROUP BY kind',
	'SELECT kind, count(DISTINCT id), round(sum(fsum)::numeric, 6), round(avg(fsum)::numeric, 6), min(fmin), max(fmax), sum(ncnt), round(avg(ncnt)::numeric, 6), sum(nn), round(avg(nn)::numeric, 6) FROM (SELECT f.id, it.kind, sum(it.val) AS fsum, min(it.val) AS fmin, max(it.val) AS fmax, count(*) AS ncnt, count(it.val) AS nn FROM facts_l f, jsonb_to_recordset(f.items) it(kind text, val float8) GROUP BY f.id, it.kind) s GROUP BY kind',
	'SELECT kind, count(*) FILTER (WHERE favg >= 7.0), count(*) FILTER (WHERE favg < 4.0), count(*) FILTER (WHERE favg > 4.0 AND favg < 7.0), count(*) FILTER (WHERE favg = 4.0), count(*) FILTER (WHERE favg IS NULL), count(DISTINCT entity_id) FROM (SELECT f.id, f.entity_id, it.kind, avg(it.val) AS favg FROM facts_l f, jsonb_to_recordset(f.items) it(kind text, val float8) GROUP BY f.id, f.entity_id, it.kind) s GROUP BY kind',
	'SELECT kind, count(*) FILTER (WHERE fsum >= 7.0) FROM (SELECT f.id, it.kind, sum(it.val) AS fsum FROM facts_l f, jsonb_to_recordset(f.items) it(kind text, val float8) GROUP BY f.id, it.kind) s GROUP BY kind'
]) q;

-- T-03. Mixed clean + dirty + L0 granules (DELETE + UPDATE + INSERT before and after VACUUM)
DELETE FROM facts_m WHERE id BETWEEN 100 AND 180;
UPDATE facts_m SET metrics = '{"score": 9.5, "lat": 2.0}' WHERE id BETWEEN 200 AND 260;
INSERT INTO facts_m VALUES (16001, 1, 'c1', 0, '{"score": 8.0, "lat": 6.0}'), (16002, 2, 'c2', 1, '{"score": 3.0}');
SELECT same('SELECT metric, count(*), count(DISTINCT id), round(avg(val)::numeric, 6), count(*) FILTER (WHERE val >= 8.0), count(DISTINCT entity_id) FILTER (WHERE val >= 8.0) FROM (SELECT f.id, f.entity_id, m.key AS metric, avg(m.value::float8) AS val FROM facts_m f, jsonb_each_text(f.metrics) m GROUP BY f.id, f.entity_id, m.key) s GROUP BY metric');
VACUUM facts_m;
SELECT same('SELECT metric, count(*), count(DISTINCT id), round(avg(val)::numeric, 6), count(*) FILTER (WHERE val >= 8.0), count(DISTINCT entity_id) FILTER (WHERE val >= 8.0) FROM (SELECT f.id, f.entity_id, m.key AS metric, avg(m.value::float8) AS val FROM facts_m f, jsonb_each_text(f.metrics) m GROUP BY f.id, f.entity_id, m.key) s GROUP BY metric');

DELETE FROM facts_l WHERE id BETWEEN 10 AND 40;
UPDATE facts_l SET items = '[{"kind": "k0", "val": 9.0}, {"kind": "k0", "val": 7.0}]' WHERE id BETWEEN 50 AND 70;
SELECT same('SELECT kind, count(*), count(DISTINCT id), round(avg(favg)::numeric, 6), round(avg(fsum)::numeric, 6), count(*) FILTER (WHERE favg >= 7.0), count(DISTINCT entity_id) FROM (SELECT f.id, f.entity_id, it.kind, avg(it.val) AS favg, sum(it.val) AS fsum FROM facts_l f, jsonb_to_recordset(f.items) it(kind text, val float8) GROUP BY f.id, f.entity_id, it.kind) s GROUP BY kind');
VACUUM facts_l;
SELECT same('SELECT kind, count(*), count(DISTINCT id), round(avg(favg)::numeric, 6), round(avg(fsum)::numeric, 6), count(*) FILTER (WHERE favg >= 7.0), count(DISTINCT entity_id) FROM (SELECT f.id, f.entity_id, it.kind, avg(it.val) AS favg, sum(it.val) AS fsum FROM facts_l f, jsonb_to_recordset(f.items) it(kind text, val float8) GROUP BY f.id, f.entity_id, it.kind) s GROUP BY kind');

-- T-04. Safe fallback under sift.agg_exact_float = on, plus NaN/Infinity exception granules
SET sift.agg_exact_float = on;
SELECT same('SELECT metric, count(*), round(avg(val)::numeric, 6) FROM (SELECT f.id, m.key AS metric, avg(m.value::float8) AS val FROM facts_m f, jsonb_each_text(f.metrics) m GROUP BY f.id, m.key) s GROUP BY metric');
RESET sift.agg_exact_float;

INSERT INTO facts_m SELECT i, 1, 'c1', 0, jsonb_build_object('score', CASE WHEN i % 2 = 0 THEN '"NaN"'::jsonb ELSE '"Infinity"'::jsonb END) FROM generate_series(16101, 16140) i;
VACUUM facts_m;
SELECT same('SELECT metric, count(*), count(*) FILTER (WHERE val >= 8.0), count(*) FILTER (WHERE val > 6.0 AND val < 8.0) FROM (SELECT f.id, m.key AS metric, avg(m.value::float8) AS val FROM facts_m f, jsonb_each_text(f.metrics) m GROUP BY f.id, m.key) s GROUP BY metric');

DROP TABLE facts_m, facts_l;
DROP FUNCTION same(text), answer(text), two_preagg_granules(text);
DROP EXTENSION pg_sift;
