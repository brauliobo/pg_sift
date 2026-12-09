-- Wave G1: explicit buckets and map cubes take priority over declared row cubes
-- and sift_table metrics.* SIFT_PCUBE_ELEMENTS registration and matching (via table_set_option(..., 'paths', ...) and table_set_paths).
-- Uses plain EXPLAIN (COSTS OFF) / EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) for PG17/PG18 parity.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET enable_memoize = off;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SET sift.async_maintenance = off;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE FUNCTION answer(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO r;
	RETURN r;
EXCEPTION WHEN OTHERS THEN
	RETURN 'error ' || SQLSTATE;
END $$;

CREATE FUNCTION explain_agg(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text;
		preagg int := 0;
		two int := 0;
		scan int := 0;
		ig int := -1;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) ' || q LOOP
		preagg := preagg + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0);
		two := two + coalesce(substring(l from 'Pre-Aggregated Granules: (\d+)')::int, 0);
		scan := scan + coalesce(substring(l from 'Granules: (\d+) scanned')::int, 0);
		IF l ~ 'Intermediate Groups: \d+' THEN
			ig := coalesce(substring(l from 'Intermediate Groups: (\d+)')::int, -1);
		END IF;
	END LOOP;
	RETURN format('preagg=%s two=%s scan=%s ig=%s', preagg, two, scan, ig);
EXCEPTION WHEN OTHERS THEN
	RETURN 'error';
END $$;

CREATE FUNCTION check_q(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text; st text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	a := answer(q);
	st := explain_agg(q);
	SET LOCAL sift.enable_agg = off;
	b := answer(q);
	RETURN (CASE WHEN a IS DISTINCT FROM b THEN 'mismatch' ELSE 'same' END) || ' ' || st || ' ' || (CASE WHEN a LIKE 'error %' THEN a ELSE 'ok' END);
END $$;

-- G1-01. Multi-path sift_col with 6 low-card row dims + 2 maps + items[] + explicit buckets on items[].score:
-- the earlier map and row cubes must leave room for the bucketed list and later map.
CREATE TABLE mp (
	id int PRIMARY KEY,
	a int NOT NULL,
	b int NOT NULL,
	c text NOT NULL,
	d int NOT NULL,
	e text NOT NULL,
	f int NOT NULL,
	m1 jsonb,
	m2 jsonb,
	items jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO mp SELECT i, i % 3, i % 4, 'c' || (i % 5), i % 6, 'e' || (i % 7), i % 2,
	jsonb_build_object('x', (i % 11) * 0.5),
	jsonb_build_object('y', (i % 13) * 0.5),
	jsonb_build_array(
		jsonb_build_object('kind', 'k' || (i % 3), 'score', ((i % 10) * 1.0)),
		jsonb_build_object('kind', 'k' || ((i + 1) % 3), 'score', (((i + 3) % 10) * 1.0))
	)
FROM generate_series(1, 16000) i;

CREATE INDEX mp_col ON mp USING sift_col (id, a, b, c, d, e, f, m1, m2, items)
	WITH (paths = 'm1.* float8, m2.* float8, items[]{kind text, score float8}',
	      preagg = 'cube(a; b; c; d); rollup(m1.*; m2.*)', buckets = 'items[].score: [4.0, 8.0]');
VACUUM (FREEZE, ANALYZE) mp;

SELECT explain_agg(q) ~ '^preagg=[1-9][0-9]* two=0 scan=0' AS items_bucket_preagg,
       check_q(q)
FROM (VALUES
	('SELECT it.kind, count(*) FILTER (WHERE it.score >= 8.0), count(*) FILTER (WHERE it.score < 4.0), count(*) FILTER (WHERE it.score = 4.0), sum(it.score) FROM mp f, jsonb_to_recordset(f.items) it(kind text, score float8) GROUP BY 1')
) t(q);

SELECT check_q('SELECT s.kind, count(*) FILTER (WHERE favg >= 8.0), count(DISTINCT a), round(avg(favg)::numeric, 6) FROM (SELECT f.id, f.a, it.kind, avg(it.score) AS favg FROM mp f, jsonb_to_recordset(f.items) it(kind text, score float8) GROUP BY f.id, f.a, it.kind) s GROUP BY s.kind') AS items_twolevel_buckets;
SELECT check_q('SELECT m.key, count(*), sum(m.value::float8), avg(m.value::float8) FROM mp f, jsonb_each_text(f.m2) m GROUP BY 1') AS later_map_not_starved;

EXPLAIN (COSTS OFF)
SELECT s.kind, count(*) FILTER (WHERE favg >= 8.0), count(DISTINCT a)
FROM (SELECT f.id, f.a, it.kind, avg(it.score) AS favg FROM mp f, jsonb_to_recordset(f.items) it(kind text, score float8) GROUP BY f.id, f.a, it.kind) s
GROUP BY s.kind;

-- G1-02. Explicit preagg = 'rollup(items[].kind)' alongside 5 row dims and maps
CREATE TABLE rp (
	id int PRIMARY KEY,
	a int NOT NULL,
	b int NOT NULL,
	c text NOT NULL,
	d int NOT NULL,
	e text NOT NULL,
	m1 jsonb,
	items jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO rp SELECT i, i % 3, i % 4, 'c' || (i % 5), i % 6, 'e' || (i % 7),
	jsonb_build_object('x', (i % 9) * 0.5),
	jsonb_build_array(jsonb_build_object('kind', 'k' || (i % 4), 'val', (i % 8) * 1.0))
FROM generate_series(1, 16000) i;

CREATE INDEX rp_col ON rp USING sift_col (id, a, b, c, d, e, m1, items)
	WITH (paths = 'm1.* float8, items[]{kind text, val float8}', preagg = 'rollup(items[].kind)');
VACUUM (FREEZE, ANALYZE) rp;

SELECT check_q('SELECT it.kind, count(*), sum(it.val), min(it.val), max(it.val) FROM rp f, jsonb_to_recordset(f.items) it(kind text, val float8) GROUP BY 1') AS rollup_elem_preagg;

-- G1-03. sift_table metrics.* SIFT_PCUBE_ELEMENTS via table_set_option(..., 'paths', ...) and table_set_paths,
-- covering NULLs, empty objects, NaN/Inf/text type mismatches, raising casts, and dirty DML
CREATE TABLE tm_opt (id int PRIMARY KEY, entity_id int NOT NULL, metrics jsonb, items jsonb) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('tm_opt', 'paths', 'metrics.* float8, items[]{kind text, weight float8}');
SELECT sift.table_set_option('tm_opt', 'preagg', 'rollup(metrics.*)') IS NOT NULL AS option_set;
INSERT INTO tm_opt SELECT i, (i % 20) + 1,
	CASE i % 10
		WHEN 0 THEN NULL
		WHEN 1 THEN '{}'
		WHEN 2 THEN '{"score": null, "lat": 6.0}'
		ELSE jsonb_build_object('score', (i % 15) * 0.5, 'lat', (i % 11) + 0.25)
	END,
	jsonb_build_array(jsonb_build_object('kind', 'k' || (i % 3), 'weight', (i % 7) * 0.5))
FROM generate_series(1, 16000) i;
VACUUM (FREEZE, ANALYZE) tm_opt;

SELECT check_q('SELECT m.key, count(*), sum(m.value::float8), avg(m.value::float8), min(m.value::float8), max(m.value::float8) FROM tm_opt t, jsonb_each_text(t.metrics) m GROUP BY 1') AS tbl_opt_map_preagg;
SELECT check_q('SELECT s.key, count(*), count(DISTINCT f_id), round(avg(val)::numeric, 6) FROM (SELECT t.id AS f_id, m.key, avg(m.value::float8) AS val FROM tm_opt t, jsonb_each_text(t.metrics) m GROUP BY t.id, m.key) s GROUP BY s.key') AS tbl_opt_twolevel;

-- Dirty DML + L0 rows preserve exact parity while clean granule stays pre-aggregated
DELETE FROM tm_opt WHERE id BETWEEN 10 AND 30;
UPDATE tm_opt SET metrics = '{"score": 9.5}' WHERE id BETWEEN 40 AND 50;
INSERT INTO tm_opt VALUES (16001, 1, '{"score": 2.0, "lat": 4.0}', '[]');
SELECT check_q('SELECT m.key, count(*), sum(m.value::float8) FROM tm_opt t, jsonb_each_text(t.metrics) m GROUP BY 1') AS tbl_opt_mixed_dml;

-- table_set_paths also produces SIFT_PCUBE_ELEMENTS for metrics.*
CREATE TABLE tm_sp (id int PRIMARY KEY, metrics jsonb) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('tm_sp', 'key_order', 'id');
SELECT sift.table_set_paths('tm_sp', 'metrics', 'metrics.* float8');
SELECT sift.table_set_option('tm_sp', 'preagg', 'rollup(metrics.*)') IS NOT NULL AS option_set;
INSERT INTO tm_sp SELECT i,
	CASE WHEN i = 100 THEN jsonb_build_object('score', 'bad_num', 'lat', 1)
		 WHEN i = 200 THEN jsonb_build_object('score', 1e400::numeric, 'lat', 2)
		 WHEN i = 300 THEN jsonb_build_object('score', 'NaN', 'lat', 'Infinity')
		 WHEN i = 400 THEN '[1, 2]'::jsonb
		 WHEN i % 10 = 0 THEN NULL
		 WHEN i % 10 = 1 THEN '{}'::jsonb
		 ELSE jsonb_build_object('score', (i % 13) * 0.5, 'lat', (i % 9) + 0.25)
	END
FROM generate_series(1, 16000) i;
VACUUM (FREEZE, ANALYZE) tm_sp;

-- Raising granule scans cleanly and raises identically; deleting exception rows lets clean granules answer from stored aggregates
SELECT check_q('SELECT m.key, count(*), sum(m.value::float8) FROM tm_sp t, jsonb_each_text(t.metrics) m GROUP BY 1') AS tbl_sp_exc_raises;
DELETE FROM tm_sp WHERE id IN (100, 200, 300, 400);
VACUUM tm_sp;
SELECT check_q('SELECT m.key, count(*), sum(m.value::float8) FROM tm_sp t, jsonb_each_text(t.metrics) m GROUP BY 1') AS tbl_sp_mixed_clean;
VACUUM FULL tm_sp;
SELECT check_q('SELECT m.key, count(*), sum(m.value::float8) FROM tm_sp t, jsonb_each_text(t.metrics) m GROUP BY 1') AS tbl_sp_all_preagg;

-- table_reset_option flushes staged L0 slabs before resetting 'paths'
CREATE TABLE tm_rst (id int PRIMARY KEY, metrics jsonb) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('tm_rst', 'paths', 'metrics.* float8');
INSERT INTO tm_rst SELECT i, jsonb_build_object('score', i % 7) FROM generate_series(1, 500) i;
SELECT sift.table_reset_option('tm_rst', 'paths');
INSERT INTO tm_rst SELECT i, jsonb_build_object('score', i % 5) FROM generate_series(501, 600) i;
VACUUM tm_rst;
SELECT count(*), sum((metrics->>'score')::int) FROM tm_rst;

DROP TABLE mp, rp, tm_opt, tm_sp, tm_rst;
DROP FUNCTION check_q(text), explain_agg(text), answer(text);
