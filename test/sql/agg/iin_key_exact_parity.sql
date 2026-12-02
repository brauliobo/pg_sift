-- Parity suite for lower(col) IN / = ANY(...) and jsonb_exists / ? edge cases across Format 1 and Format 2.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET client_min_messages = warning;

CREATE TABLE facts (
	entity_id int PRIMARY KEY,
	event_date date NOT NULL,
	code text COLLATE "C",
	tags text NOT NULL,
	analysis jsonb
);

INSERT INTO facts
SELECT i,
	date '2026-01-01' + (i % 15),
	CASE i % 10 WHEN 0 THEN NULL WHEN 1 THEN 'Alpha' WHEN 2 THEN 'BETA' WHEN 3 THEN 'gamma'
				WHEN 4 THEN 'Delta' WHEN 5 THEN '' WHEN 6 THEN U&'\0130stanbul' WHEN 7 THEN U&'\212Aelvin'
				WHEN 8 THEN 'CAF' || U&'\00C9' ELSE 'Other' END,
	concat_ws(' ', CASE WHEN i % 2 = 0 THEN 'common' END, 'tok' || (i % 5)),
	CASE i % 8 WHEN 0 THEN NULL WHEN 1 THEN '{"other": 1}'::jsonb WHEN 2 THEN '{"mapped": null}'::jsonb
			   WHEN 3 THEN '{"mapped": "str"}'::jsonb WHEN 4 THEN '{"mapped": 42}'::jsonb
			   WHEN 5 THEN '["mapped"]'::jsonb WHEN 6 THEN '"mapped"'::jsonb ELSE '[1, 2]'::jsonb END
FROM generate_series(1, 2400) i;

CREATE TABLE facts_heap AS SELECT * FROM facts;
CREATE INDEX facts_text ON facts USING sift (tags);
CREATE INDEX facts_col ON facts USING sift_col (entity_id, event_date, code, analysis sift.col_jsonb_ops)
	WITH (key_order = 'entity_id', paths = 'analysis.mapped int4');
ANALYZE facts;
VACUUM (FREEZE, ANALYZE) facts;

CREATE FUNCTION same_as_heap(q text, agg bool) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	PERFORM set_config('sift.enable_agg', agg::text, true);
	PERFORM set_config('sift.agg_force', agg::text, true);
	PERFORM set_config('enable_nestloop', 'off', true);
	EXECUTE format('SELECT coalesce(string_agg(r::text, '';'' ORDER BY r::text), '''') FROM (%s) r', q) INTO a;
	EXECUTE format('SELECT coalesce(string_agg(r::text, '';'' ORDER BY r::text), '''') FROM (%s) r', replace(q, 'FROM facts', 'FROM facts_heap')) INTO b;
	RETURN a = b;
END $$;

SELECT name, same_as_heap(q, false) AS hybrid_or_scan_same, same_as_heap(q, true) AS agg_same FROM (VALUES
	('iin_ascii',      'SELECT entity_id FROM facts WHERE tags @@> ''common'' AND lower(code) IN (''alpha'', ''beta'', '''')'),
	('iin_any',        'SELECT entity_id FROM facts WHERE tags @@> ''common'' AND lower(code) = ANY(ARRAY[''delta'', ''ALPHA''])'),
	('iin_nonascii',   'SELECT entity_id FROM facts WHERE tags @@> ''common'' AND lower(code) IN (''alpha'', ''caf'' || U&''\00E9'')'),
	('ieq',            'SELECT entity_id FROM facts WHERE tags @@> ''common'' AND lower(code) = ''alpha'''),
	('agg_iin',        'SELECT event_date, count(*) FROM facts WHERE lower(code) IN (''alpha'', ''beta'') GROUP BY event_date'),
	('agg_iin_nonasc', 'SELECT count(*) FROM facts WHERE lower(code) = ANY(ARRAY[''alpha'', ''caf'' || U&''\00E9''])'),
	('key_exists_op',  'SELECT count(*) FROM facts WHERE analysis ? ''mapped'''),
	('key_exists_fn',  'SELECT event_date, count(*) FROM facts WHERE jsonb_exists(analysis, ''mapped'') GROUP BY event_date'),
	('key_not_exists', 'SELECT count(*) FROM facts WHERE NOT (analysis ? ''mapped'')')
) t(name, q) ORDER BY name;

DROP FUNCTION same_as_heap(text, bool);
DROP TABLE facts, facts_heap;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift;
