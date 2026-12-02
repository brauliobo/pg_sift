-- Format major 2: jsonb_array_length of a declared list compared with an integer in a WHERE is also a scan key of the element count its group leaf holds, whose zones prune granules; a value that
-- is no array is an exception of the leaf that the batch qual decides, PostgreSQL's error included. A float zone says whether every value of its granule is an integer below 2^53
-- (SIFT_ZONE_ALL_INT_EXACT), which rules out an equality with a fraction; an integral value of a shredded float8 leaf is exactly its JSON number, so that a containment of an integer reads
-- no row again from the heap, of a top-level path or of the member of a map. Every query runs with and without the aggregate scan, and the answers must be the same.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
\set VERBOSITY terse

CREATE FUNCTION answer(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	r text;
BEGIN
	EXECUTE 'SELECT s::text FROM (' || q || ') s' INTO r;
	RETURN r;
END $$;
CREATE FUNCTION error_of(q text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE q;
	RETURN 'no error';
EXCEPTION WHEN OTHERS THEN
	RETURN SQLERRM;
END $$;
CREATE FUNCTION heap_answer(q text) RETURNS text LANGUAGE sql SET sift.enable_agg = off AS $$ SELECT answer(q) $$;
CREATE FUNCTION heap_error_of(q text) RETURNS text LANGUAGE sql SET sift.enable_agg = off AS $$ SELECT error_of(q) $$;
CREATE FUNCTION same(q text) RETURNS text LANGUAGE sql AS $$
	SELECT CASE WHEN a IS NOT DISTINCT FROM h THEN 'same: ' || a ELSE 'DIFFERS: ' || a || ' vs ' || h END FROM answer(q) a, heap_answer(q) h $$;
-- the error of a query, the same with and without the aggregate scan
CREATE FUNCTION same_error(q text) RETURNS text LANGUAGE sql AS $$
	SELECT CASE WHEN a = h THEN 'same: ' || a ELSE 'DIFFERS: ' || a || ' vs ' || h END FROM error_of(q) a, heap_error_of(q) h $$;
-- the counters of the plan of q: granules pruned by zone map, rows read again from the heap
CREATE FUNCTION scan_counts(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	line text;
	pruned text := '-';
	reread text := '0';
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		pruned := coalesce(substring(line FROM '(\d+) pruned by zone map'), pruned);
		reread := coalesce(substring(line FROM 'Rows Reread From Heap: (\d+)'), reread);
	END LOOP;
	RETURN 'pruned ' || pruned || ', reread ' || reread;
END $$;

-- jsonb_array_length: four granules of 8192 rows, of empty lists, of one element, of three, and of SQL NULL documents, missing keys and lists of two
CREATE TABLE facts (entity_id int, metrics jsonb);
INSERT INTO facts SELECT i, CASE i / 8192
	WHEN 0 THEN '{"items": []}'
	WHEN 1 THEN jsonb_build_object('items', jsonb_build_array(i))
	WHEN 2 THEN jsonb_build_object('items', jsonb_build_array(i, i, i))
	ELSE CASE i % 3 WHEN 0 THEN NULL WHEN 1 THEN '{}' ELSE jsonb_build_object('items', jsonb_build_array(i, i)) END END::jsonb
FROM generate_series(0, 4 * 8192 - 1) i;
CREATE INDEX facts_col ON facts USING sift_col (entity_id, metrics) WITH (paths = 'metrics.items[] int8');
VACUUM ANALYZE facts;
CREATE TABLE length_q (q text);
INSERT INTO length_q VALUES
	('SELECT count(*) FROM facts WHERE jsonb_array_length(metrics -> ''items'') > 0'),
	('SELECT count(*) FROM facts WHERE jsonb_array_length(metrics -> ''items'') >= 1'),
	('SELECT count(*) FROM facts WHERE jsonb_array_length(metrics -> ''items'') = 0'),
	('SELECT count(*) FROM facts WHERE jsonb_array_length(metrics -> ''items'') <> 0'),
	('SELECT count(*) FROM facts WHERE jsonb_array_length(metrics -> ''items'') > 2'),
	('SELECT count(*) FROM facts WHERE jsonb_array_length(metrics -> ''items'') < 3'),
	('SELECT count(*) FROM facts WHERE jsonb_array_length(metrics -> ''items'') <= 1::int8'),
	('SELECT count(*) FROM facts WHERE 1 < jsonb_array_length(metrics -> ''items'')'),
	('SELECT count(*) FROM facts WHERE jsonb_array_length(metrics -> ''items'') = 5000000000'),
	('SELECT count(*), sum(jsonb_array_length(metrics -> ''items'')) FROM facts WHERE jsonb_array_length(metrics -> ''items'') > 0 AND entity_id % 2 = 0'),
	('SELECT count(*) FILTER (WHERE jsonb_array_length(metrics -> ''items'') > 0) || ''/'' || count(*) FILTER (WHERE jsonb_array_length(metrics -> ''items'') = 0) FROM facts');
SELECT q, same(q), scan_counts(q) FROM length_q ORDER BY ctid;

-- a value that is no array raises in PostgreSQL wherever the comparison reads it: its granule is never pruned, and the batch qual raises its error
INSERT INTO facts VALUES (-1, '{"items": null}');
SELECT same_error('SELECT count(*) FROM facts WHERE jsonb_array_length(metrics -> ''items'') > 0');
VACUUM facts;
SELECT same_error('SELECT count(*) FROM facts WHERE jsonb_array_length(metrics -> ''items'') > 0');
DELETE FROM facts WHERE entity_id = -1;
INSERT INTO facts VALUES (-2, '{"items": 5}'), (-3, '{"items": {"a": 1}}'), (-4, '[1, 2]'), (-5, '"items"');
VACUUM facts;
SELECT same_error('SELECT count(*) FROM facts WHERE jsonb_array_length(metrics -> ''items'') > 0');
SELECT same_error('SELECT count(*) FROM facts WHERE jsonb_array_length(metrics -> ''items'') = 0 AND entity_id <> -3');
DELETE FROM facts WHERE entity_id IN (-2, -3);
VACUUM facts;
SELECT same('SELECT count(*) FROM facts WHERE jsonb_array_length(metrics -> ''items'') > 0');

-- a document that is itself the list
CREATE TABLE items (entity_id int, analysis jsonb);
INSERT INTO items SELECT i, CASE WHEN i < 8192 THEN '[]' ELSE jsonb_build_array(jsonb_build_object('event_date', i)) END::jsonb FROM generate_series(0, 2 * 8192 - 1) i;
CREATE INDEX items_col ON items USING sift_col (entity_id, analysis) WITH (paths = 'analysis[]{event_date int8}');
VACUUM ANALYZE items;
SELECT q, same(q), scan_counts(q) FROM (VALUES ('SELECT count(*) FROM items WHERE jsonb_array_length(analysis) = 1'), ('SELECT count(*) FROM items WHERE jsonb_array_length(analysis) = 0')) v(q);
INSERT INTO items VALUES (-1, '{"event_date": 1}');
SELECT same_error('SELECT count(*) FROM items WHERE jsonb_array_length(analysis) = 1');

-- the zone of a float column of integers rules out = of a fraction between its ends: of the granules of integers, of fractions, of negative integers and of integers and NaN, only the one of
-- fractions can hold 9000.5
CREATE TABLE measures (entity_id int, score float8);
INSERT INTO measures SELECT i, CASE i / 8192 WHEN 0 THEN i WHEN 1 THEN i + 0.5 WHEN 2 THEN -i ELSE CASE WHEN i % 2 = 0 THEN i ELSE 'NaN'::float8 END END FROM generate_series(0, 4 * 8192 - 1) i;
CREATE INDEX measures_col ON measures USING sift_col (entity_id, score);
VACUUM ANALYZE measures;
SELECT q, same(q), scan_counts(q) FROM (VALUES
	('SELECT count(*) FROM measures WHERE score = 100.5'),
	('SELECT count(*) FROM measures WHERE score = -20000.5'),
	('SELECT count(*) FROM measures WHERE score = 100'),
	('SELECT count(*) FROM measures WHERE score = 9000.5'),
	('SELECT count(*) FROM measures WHERE score = ''NaN'''),
	('SELECT count(*) FROM measures WHERE score <> 100.5')) v(q);
-- the verdicts of a zone of the integers 10 to 20 without and with SIFT_ZONE_ALL_INT_EXACT (SiftColOp: EQ 1, NE 2, IN 7; zone flags: FLOAT 32, ALL_INT_EXACT 16777216)
CREATE FUNCTION zv_f8(op int, c float8[], lo float8, hi float8, nnull int, nrows int, flags int) RETURNS text LANGUAGE C AS 'pg_sift', 'sift_test_zone_verdict_f8';
SELECT op, c, zv_f8(op, c, 10, 20, 0, 8192, 32) AS floats, zv_f8(op, c, 10, 20, 0, 8192, 32 | 16777216) AS integers
FROM (VALUES (1, '{15}'::float8[]), (1, '{15.5}'), (1, '{NaN}'), (1, '{9007199254740993}'), (2, '{15.5}'), (2, '{15}'), (7, '{15.5, 30}'), (7, '{15.5, 15}')) v(op, c);

-- an integer of a float8 leaf is its JSON number: 5.00000000000000000001 and 9007199254740993 are exceptions (their doubles are integers they are not), 5.0 equals 5
CREATE TABLE analysis (entity_id int, metrics jsonb);
INSERT INTO analysis SELECT i, jsonb_build_object('score', (ARRAY['5', '5.0', '5.5', '5.00000000000000000001', '9007199254740993', '9007199254740992', '-5', 'null', '"5"', '4.999999999999999999'])[i % 10 + 1]::jsonb)
FROM generate_series(1, 20000) i;
INSERT INTO analysis VALUES (0, NULL), (-1, '[5]'), (-2, '5'), (-3, '{}');
CREATE INDEX analysis_col ON analysis USING sift_col (entity_id, metrics) WITH (paths = 'metrics.score float8');
VACUUM ANALYZE analysis;
SELECT q, same(q), scan_counts(q) FROM (VALUES
	('SELECT count(*) FROM analysis WHERE metrics @> ''{"score": 5}'''),
	('SELECT count(*) FROM analysis WHERE metrics @> ''{"score": -5}'''),
	('SELECT count(*) FROM analysis WHERE metrics @> ''{"score": 9007199254740992}'''),
	('SELECT count(*) FROM analysis WHERE NOT metrics @> ''{"score": 5}'''),
	('SELECT count(*) FROM analysis WHERE (metrics @> ''{"score": 5}'') IS NOT TRUE'),
	('SELECT count(*) FROM analysis WHERE (metrics ->> ''score'')::float8 = 5'),
	('SELECT count(*) FROM analysis WHERE metrics -> ''score'' = ''5''')) v(q);

-- the member of a map of float8 values: a JSON null equals no number, a missing key is NULL, a document that is no object has no member
CREATE TABLE maps (entity_id int, metrics jsonb);
INSERT INTO maps SELECT i, (ARRAY['{"k": 5, "j": 1}', '{"k": null}', '{"j": 5}', '{"k": 5.5}', '{"k": "5"}', '{"k": 5.00000000000000000001}', '{"k": 5.0, "j": 2}'])[i % 7 + 1]::jsonb
FROM generate_series(1, 20000) i;
INSERT INTO maps VALUES (0, NULL), (-1, '[5]'), (-2, '5');
CREATE INDEX maps_col ON maps USING sift_col (entity_id, metrics) WITH (paths = 'metrics.* float8');
VACUUM ANALYZE maps;
SELECT q, same(q), scan_counts(q) FROM (VALUES
	('SELECT count(*) FROM maps WHERE metrics @> ''{"k": 5}'''),
	('SELECT count(*) FROM maps WHERE metrics @> ''{"k": 5, "j": 1}'''),
	('SELECT count(*) FROM maps WHERE metrics @> ''{"k": -5}'''),
	('SELECT count(*) FROM maps WHERE NOT metrics @> ''{"k": 5}'''),
	('SELECT count(*) FROM maps WHERE (metrics @> ''{"k": 5}'') IS NOT TRUE'),
	('SELECT count(*) FILTER (WHERE metrics @> ''{"k": 5}'') || ''/'' || count(*) FILTER (WHERE NOT metrics @> ''{"k": 5}'') FROM maps')) v(q);

DROP TABLE facts, length_q, items, measures, analysis, maps;
DROP FUNCTION same(text), same_error(text), answer(text), error_of(text), heap_answer(text), heap_error_of(text), scan_counts(text),
	zv_f8(int, float8[], float8, float8, int, int, int);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
