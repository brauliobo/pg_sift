\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 100;

CREATE TABLE docs_heap (id int PRIMARY KEY, k1 int NOT NULL, meta jsonb, metrics jsonb, items jsonb) USING heap;
CREATE TABLE docs_col (LIKE docs_heap INCLUDING ALL) USING heap;
CREATE TABLE docs_tbl (LIKE docs_heap INCLUDING ALL) USING sift_table;
CREATE TABLE auto_col (LIKE docs_heap INCLUDING ALL) USING heap;
CREATE TABLE auto_tbl (LIKE docs_heap INCLUDING ALL) USING sift_table;

\set paths 'meta.i2 int2, meta.i4 int4, meta.i8 int8, meta.f4 float4, meta.f8 float8, meta.flag bool, meta.kind text, metrics.* float8, items[]{kind text, score int4}'
SELECT sift.table_set_option('docs_tbl', 'paths', :'paths');
SELECT sift.table_set_option('auto_tbl', 'paths', 'auto');

INSERT INTO docs_heap
SELECT i, i % 7,
	CASE i % 17 WHEN 0 THEN NULL WHEN 1 THEN '{}'::jsonb ELSE jsonb_build_object(
		'i2', i % 101 - 50, 'i4', i % 21 * 100000, 'i8', i::bigint * 10000000000,
		'f4', (i % 37 - 18) * 0.25, 'f8', (i % 43 - 21) * 0.125,
		'flag', i % 3 = 0, 'kind', 'k' || i % 5) END,
	jsonb_build_object('score', (i % 53) * 0.25, 'value_num', CASE WHEN i % 4 = 0 THEN i * 0.5 END),
	jsonb_build_array(jsonb_build_object('kind', 'k' || i % 5, 'score', i % 13),
		jsonb_build_object('kind', 'k' || i % 3, 'score', i % 17))
FROM generate_series(1, 630) i;
INSERT INTO docs_heap VALUES
	(631, 1, '{"i4":"12","i8":null,"flag":"true","kind":["k0"]}', '{"score":"3.5","value_num":null}', '[]'),
	(632, 1, '{"i4":"bad","f8":"bad","kind":null}', '{"score":false}', '[]'),
	(633, 2, '{"i4":2147483648,"f8":0.125,"kind":{"k":1}}', '{"score":null}', NULL),
	(634, 2, '{"i4":null,"i8":"9000000000","f4":"2.5","kind":true}', NULL, '[{"kind":"k0","score":null}]');
INSERT INTO docs_col SELECT * FROM docs_heap;
INSERT INTO docs_tbl SELECT * FROM docs_heap;
INSERT INTO auto_col SELECT * FROM docs_heap;
INSERT INTO auto_tbl SELECT * FROM docs_heap;
CREATE INDEX docs_idx ON docs_col USING sift_col (id, k1, meta, metrics, items) WITH (paths = :'paths');
CREATE INDEX auto_idx ON auto_col USING sift_col (id, k1, meta, metrics, items) WITH (paths = 'auto');
VACUUM (FREEZE, ANALYZE) docs_heap, docs_col, docs_tbl, auto_col, auto_tbl;

CREATE FUNCTION pg_temp.json_same(q text, col text, tbl text, error_state text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE heap_rows text; col_rows text; tbl_rows text;
BEGIN
	SET LOCAL sift.enable_agg = off;
	IF error_state IS NOT NULL THEN
		heap_rows := sift_helpers.statement_outcome(format(q, 'docs_heap'));
		SET LOCAL sift.enable_agg = on;
		col_rows := sift_helpers.statement_outcome(format(q, col));
		tbl_rows := sift_helpers.statement_outcome(format(q, tbl));
		RETURN left(heap_rows, 5) = error_state AND heap_rows = col_rows AND heap_rows = tbl_rows;
	END IF;
	heap_rows := sift_helpers.sorted_rows(format(q, 'docs_heap'));
	SET LOCAL sift.enable_agg = on;
	col_rows := sift_helpers.sorted_rows(format(q, col));
	tbl_rows := sift_helpers.sorted_rows(format(q, tbl));
	RETURN heap_rows IS NOT NULL AND heap_rows = col_rows AND heap_rows = tbl_rows;
END $$;

CREATE TEMP TABLE json_cases (name text PRIMARY KEY, q text, error_state text);
INSERT INTO json_cases VALUES
	('scalar ints', $$SELECT k1, sum((meta->>'i2')::int2), sum((meta->>'i4')::int), max((meta->>'i8')::int8) FROM %I WHERE id <= 631 GROUP BY k1$$, NULL),
	('scalar floats', $$SELECT k1, sum((meta->>'f4')::float4), sum((meta->>'f8')::float8) FROM %I WHERE id <> 632 GROUP BY k1$$, NULL),
	('scalar bool/text', $$SELECT meta->>'kind', (meta->>'flag')::bool, count(*) FROM %I GROUP BY 1, 2$$, NULL),
	('wildcard', $$SELECT k1, sum((metrics->>'score')::float8), max((metrics->>'value_num')::float8) FROM %I WHERE id <> 632 GROUP BY k1$$, NULL),
	('numeric', $$SELECT k1, sum((meta->>'i4')::numeric), sum((meta->>'f8')::numeric) FROM %I WHERE id <> 632 GROUP BY k1$$, NULL),
	('each', $$SELECT e.key, jsonb_typeof(e.value), count(*) FROM %I f CROSS JOIN LATERAL jsonb_each(f.metrics) e GROUP BY 1, 2$$, NULL),
	('recordset', $$SELECT i.kind, count(*), sum(i.score) FROM %I f CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS i(kind text, score int) GROUP BY i.kind$$, NULL),
	('contains/exists', $$SELECT k1, count(*) FILTER (WHERE meta @> '{"flag":true}'), count(*) FILTER (WHERE meta ? 'i4') FROM %I GROUP BY k1$$, NULL),
	('mixed types', $$SELECT jsonb_typeof(meta->'i4'), jsonb_typeof(meta->'kind'), count(*) FROM %I GROUP BY 1, 2$$, NULL),
	('invalid int', $$SELECT sum((meta->>'i4')::int) FROM %I WHERE id = 632$$, '22P02'),
	('invalid float', $$SELECT sum((meta->>'f8')::float8) FROM %I WHERE id = 632$$, '22P02'),
	('integer overflow', $$SELECT sum((meta->>'i4')::int) FROM %I WHERE id = 633$$, '22003');

SELECT name, pg_temp.json_same(q, 'docs_col', 'docs_tbl', error_state) AS explicit_matching,
       pg_temp.json_same(q, 'auto_col', 'auto_tbl', error_state) AS auto_matching
FROM json_cases ORDER BY name;
SELECT sift_helpers.plan_pushed(sift_helpers.plan_text(format(q, 'docs_col'))) AS explicit_col_pushdown,
       sift_helpers.plan_pushed(sift_helpers.plan_text(format(q, 'docs_tbl'))) AS explicit_tbl_pushdown,
       sift_helpers.plan_pushed(sift_helpers.plan_text(format(q, 'auto_col'))) AS auto_col_pushdown,
       sift_helpers.plan_pushed(sift_helpers.plan_text(format(q, 'auto_tbl'))) AS auto_tbl_pushdown
FROM json_cases WHERE name = 'scalar bool/text';

DROP TABLE docs_heap, docs_col, docs_tbl, auto_col, auto_tbl;
DROP EXTENSION pg_sift_helpers, pg_sift;
