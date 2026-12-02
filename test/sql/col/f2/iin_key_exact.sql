-- Format 2: SIFT_COLOP_IIN (case-insensitive IN / = ANY pushdown with ASCII SIMD dict fold and non-ASCII fallback)
-- and decoupled SIFT_ZONE_KEY_EXACT (jsonb_exists / ? granule zone verdicts & compressed chunk filtering).
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=1024,l0_slab_flush_rows=512';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET client_min_messages = warning;

-- 1. SIFT_COLOP_IIN across Hybrid Scan, Sift Aggregate, dictionary-encoded and raw text chunks, NULLs, and non-ASCII fallback
CREATE TABLE facts (
	entity_id int PRIMARY KEY,
	event_date date NOT NULL,
	code text COLLATE "C",
	code_utf8 text COLLATE pg_c_utf8,
	raw_code text COLLATE "C",
	tags text NOT NULL
);

-- Pure ASCII dictionary entries in part 1 (entities 1..16384), plus NULLs, empty strings, and mixed case;
-- raw_code has high cardinality so chunks use non-dictionary raw text encoding.
INSERT INTO facts
SELECT i,
	date '2026-01-01' + (i % 30),
	CASE WHEN i % 19 = 0 THEN NULL
		 WHEN i <= 2048 THEN (ARRAY['Alpha', 'BETA', 'gamma', 'Delta'])[1 + i % 4]
		 WHEN i <= 4096 THEN 'Epsilon'
		 WHEN i % 23 = 0 THEN ''
		 ELSE 'Other_' || (i % 37) END,
	CASE WHEN i % 19 = 0 THEN NULL
		 WHEN i % 101 = 0 THEN U&'\212Aelvin'
		 WHEN i % 103 = 0 THEN 'Kelvin'
		 ELSE 'Key_' || (i % 20) END,
	CASE WHEN i % 17 = 0 THEN NULL
		 WHEN i % 13 = 0 THEN 'RawMatch_' || (i % 5)
		 WHEN i % 13 = 1 THEN 'RAWMATCH_' || (i % 5)
		 ELSE 'raw_' || i END,
	concat_ws(' ', CASE WHEN i % 2 = 0 THEN 'common' END, 'tok' || (i % 7))
FROM generate_series(1, 16384) i;

CREATE TABLE facts_heap AS SELECT * FROM facts;
CREATE INDEX facts_text ON facts USING sift (tags);
CREATE INDEX facts_col ON facts USING sift_col (entity_id, event_date, code, code_utf8, raw_code) WITH (key_order = 'entity_id');
ANALYZE facts;
VACUUM (FREEZE, ANALYZE) facts;

-- Verify Hybrid Scan EXPLAIN plan pushes lower(code) = ANY(...)
SET enable_nestloop = off;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM facts WHERE tags @@> 'common' AND lower(code) IN ('alpha', 'delta') AND entity_id <= 16384;

-- Verify Hybrid Scan pruning/filtering counters on pure-ASCII dict column (compressed > 0, late_skipped > 0, recheck = 0)
DO $$
DECLARE c bigint[]; n bigint;
BEGIN
	PERFORM sift._test_f2_scan_counters(true);
	SELECT count(*) INTO n FROM facts WHERE tags @@> 'common' AND lower(code) IN ('epsilon') AND entity_id <= 16384;
	c := sift._test_f2_scan_counters(true);
	IF n <> 970 OR c[9] = 0 OR c[10] = 0 OR c[2] <> 0 THEN
		RAISE EXCEPTION 'expected dict compressed filtering with zero recheck, got n=%, counters=%', n, c;
	END IF;
END $$;

-- Verify Sift Aggregate EXPLAIN plan and dict compressed filtering counters (no BM25 index predicate)
SET sift.agg_force = on;
EXPLAIN (COSTS OFF)
SELECT count(*), sum(entity_id) FROM facts WHERE lower(code) IN ('alpha', 'delta');

DO $$
DECLARE c bigint[]; n bigint;
BEGIN
	PERFORM sift._test_f2_scan_counters(true);
	SELECT count(*) INTO n FROM facts WHERE lower(code) = ANY(ARRAY['epsilon']);
	c := sift._test_f2_scan_counters(true);
	IF n <> 1940 OR c[9] = 0 OR c[10] = 0 THEN
		RAISE EXCEPTION 'expected SiftAgg dict filtering, got n=%, counters=%', n, c;
	END IF;
END $$;
RESET sift.agg_force;

-- Parity checks against heap twin across Hybrid Scan and Sift Aggregate
CREATE FUNCTION check_parity(q text, force_agg bool) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	PERFORM set_config('sift.enable_agg', force_agg::text, true);
	PERFORM set_config('sift.agg_force', force_agg::text, true);
	EXECUTE format('SELECT coalesce(string_agg(r::text, '';'' ORDER BY r::text), '''') FROM (%s) r', q) INTO a;
	EXECUTE format('SELECT coalesce(string_agg(r::text, '';'' ORDER BY r::text), '''') FROM (%s) r', replace(q, 'FROM facts', 'FROM facts_heap')) INTO b;
	IF a <> b THEN
		RAISE EXCEPTION 'parity mismatch (agg=%): % vs % for %', force_agg, a, b, q;
	END IF;
	RETURN true;
END $$;

SELECT name, check_parity(q, false) AS hybrid_ok, check_parity(q, true) AS agg_ok FROM (VALUES
	('iin_basic',       'SELECT entity_id FROM facts WHERE tags @@> ''common'' AND lower(code) IN (''alpha'', ''beta'')'),
	('iin_any',         'SELECT entity_id FROM facts WHERE tags @@> ''common'' AND lower(code) = ANY(ARRAY[''alpha'', ''GAMMA'', ''delta''])'),
	('iin_empty_str',   'SELECT entity_id FROM facts WHERE tags @@> ''common'' AND lower(code) IN ('''', ''beta'')'),
	('iin_all_upper',   'SELECT entity_id FROM facts WHERE tags @@> ''common'' AND lower(code) IN (''ALPHA'', ''BETA'')'),
	('iin_empty_arr',   'SELECT entity_id FROM facts WHERE tags @@> ''common'' AND lower(code) = ANY(ARRAY[]::text[])'),
	('iin_null_arr',    'SELECT entity_id FROM facts WHERE tags @@> ''common'' AND lower(code) = ANY(ARRAY[NULL::text, ''alpha''])'),
	('ieq_single',      'SELECT entity_id FROM facts WHERE tags @@> ''common'' AND lower(code) = ''alpha'''),
	('raw_text_iin',    'SELECT entity_id FROM facts WHERE tags @@> ''common'' AND lower(raw_code) IN (''rawmatch_0'', ''rawmatch_2'')'),
	('utf8_coll_iin',   'SELECT entity_id FROM facts WHERE tags @@> ''common'' AND lower(code_utf8) IN (''kelvin'', ''key_1'')'),
	('nonascii_lit',    'SELECT entity_id FROM facts WHERE tags @@> ''common'' AND lower(code) IN (''alpha'', ''caf'' || U&''\00E9'')')
) t(name, q) ORDER BY name;

-- Runtime Param with SIFT_COLOP_IIN
PREPARE p_iin(text[]) AS SELECT count(*), sum(entity_id) FROM facts WHERE tags @@> 'common' AND lower(code) = ANY($1);
SET plan_cache_mode = force_generic_plan;
EXECUTE p_iin(ARRAY['alpha', 'delta']);
SELECT count(*), sum(entity_id) FROM facts_heap WHERE tags @@> 'common' AND lower(code) = ANY(ARRAY['alpha', 'delta']);
EXECUTE p_iin(ARRAY['epsilon']);
SELECT count(*), sum(entity_id) FROM facts_heap WHERE tags @@> 'common' AND lower(code) = ANY(ARRAY['epsilon']);
RESET plan_cache_mode;
DEALLOCATE p_iin;

-- Non-ASCII dictionary entries mixed with ASCII entries: clean fallback for non-ASCII, exact parity for all rows
INSERT INTO facts
SELECT 20000 + i, date '2026-02-01',
	CASE i % 5 WHEN 0 THEN U&'\0130stanbul' WHEN 1 THEN U&'\212Aelvin' WHEN 2 THEN 'CAF' || U&'\00C9' WHEN 3 THEN 'Alpha' ELSE NULL END,
	'k', 'raw', 'common'
FROM generate_series(1, 2000) i;
INSERT INTO facts_heap SELECT * FROM facts WHERE entity_id > 20000;
VACUUM (FREEZE, ANALYZE) facts;

SELECT check_parity('SELECT entity_id FROM facts WHERE tags @@> ''common'' AND lower(code) IN (''alpha'', ''kelvin'', ''istanbul'')', false) AS mixed_dict_hybrid,
	   check_parity('SELECT entity_id FROM facts WHERE tags @@> ''common'' AND lower(code) IN (''alpha'', ''caf'' || U&''\00E9'')', true) AS mixed_dict_agg;

-- 2. Decoupled SIFT_ZONE_KEY_EXACT for jsonb_exists(analysis, 'mapped') / analysis ? 'mapped'
CREATE TABLE facts_json (entity_id int, event_date date, analysis jsonb);
-- Granule 1 (1..1024): key absent on all rows, with non-object JSONB & SQL NULL (SEC_VARIANT_EXC non-empty!)
INSERT INTO facts_json
SELECT i, date '2026-01-01',
	CASE i % 5 WHEN 0 THEN NULL WHEN 1 THEN '{"other": 1}'::jsonb WHEN 2 THEN '[1, 2]'::jsonb WHEN 3 THEN '"other"'::jsonb ELSE 'null'::jsonb END
FROM generate_series(1, 1024) i;
-- Granule 2 (1025..2048): key present on all rows, with heterogeneous types, JSON null, and non-object rootkey!
INSERT INTO facts_json
SELECT i, date '2026-01-02',
	CASE i % 6 WHEN 0 THEN '{"mapped": null}'::jsonb WHEN 1 THEN '{"mapped": "str"}'::jsonb WHEN 2 THEN '{"mapped": true}'::jsonb
			   WHEN 3 THEN '["mapped"]'::jsonb WHEN 4 THEN '"mapped"'::jsonb ELSE jsonb_build_object('mapped', i) END
FROM generate_series(1025, 2048) i;
-- Granule 3 (2049..3072): mixed key presence (JSON null, missing key, SQL NULL, non-object array/scalar, typed int)
INSERT INTO facts_json
SELECT i, date '2026-01-03',
	CASE i % 7 WHEN 0 THEN NULL WHEN 1 THEN '{"other": 1}'::jsonb WHEN 2 THEN '{"mapped": null}'::jsonb WHEN 3 THEN '["mapped"]'::jsonb
			   WHEN 4 THEN '[1, 2]'::jsonb WHEN 5 THEN '"mapped"'::jsonb ELSE jsonb_build_object('mapped', i) END
FROM generate_series(2049, 3072) i;

CREATE TABLE facts_json_heap AS SELECT * FROM facts_json;
CREATE INDEX facts_json_col ON facts_json USING sift_col (entity_id, event_date, analysis sift.col_jsonb_ops)
	WITH (key_order = 'entity_id', paths = 'analysis.mapped int4');
VACUUM (FREEZE, ANALYZE) facts_json;

-- Verify zone verdicts (zone_skipped > 0 for Granule 1) and compressed chunk filtering (compressed > 0 for Granule 3)
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = on;
SET sift.enable_agg = off;

EXPLAIN (COSTS OFF) SELECT entity_id FROM facts_json WHERE analysis ? 'mapped';

DO $$
DECLARE c bigint[]; n bigint;
BEGIN
	PERFORM sift._test_f2_scan_counters(true);
	SELECT count(*) INTO n FROM facts_json WHERE analysis ? 'mapped';
	c := sift._test_f2_scan_counters(true);
	IF n <> 1610 OR c[3] = 0 OR c[9] = 0 OR c[2] <> 0 THEN
		RAISE EXCEPTION 'expected SIFT_ZONE_KEY_EXACT pruning (zone_skipped>0) & chunk filter (compressed>0), got n=%, counters=%', n, c;
	END IF;
END $$;

-- Verify jsonb_exists(analysis, 'mapped') through Sift Aggregate also uses SIFT_ZONE_KEY_EXACT pruning & chunk filtering
SET sift.enable_agg = on;
SET sift.agg_force = on;
EXPLAIN (COSTS OFF) SELECT count(*) FROM facts_json WHERE jsonb_exists(analysis, 'mapped');
DO $$
DECLARE c bigint[]; n bigint;
BEGIN
	PERFORM sift._test_f2_scan_counters(true);
	SELECT count(*) INTO n FROM facts_json WHERE jsonb_exists(analysis, 'mapped');
	c := sift._test_f2_scan_counters(true);
	IF n <> 1610 OR c[3] = 0 OR c[9] = 0 THEN
		RAISE EXCEPTION 'expected SiftAgg jsonb_exists zone_skipped>0 & compressed>0, got n=%, counters=%', n, c;
	END IF;
END $$;
RESET sift.agg_force;
SET sift.enable_agg = off;

SELECT sift_helpers.f2_same('SELECT entity_id FROM facts_json WHERE analysis ? ''mapped''', false) AS bitmap_exists,
	   sift_helpers.f2_same('SELECT entity_id FROM facts_json WHERE jsonb_exists(analysis, ''mapped'')', false) AS bitmap_fn,
	   sift_helpers.f2_same('SELECT entity_id FROM facts_json WHERE NOT (analysis ? ''mapped'')', false) AS bitmap_not,
	   sift_helpers.f2_same('SELECT entity_id FROM facts_json WHERE analysis IS NULL', false) AS bitmap_null;

-- Verify col_delta update on Granule 1 (all-absent -> present) and Granule 2 (all-present -> absent) preserves exact parity
UPDATE facts_json SET analysis = '{"mapped": null}'::jsonb WHERE entity_id IN (1, 2, 3);
UPDATE facts_json_heap SET analysis = '{"mapped": null}'::jsonb WHERE entity_id IN (1, 2, 3);
UPDATE facts_json SET analysis = '{"other": 9}'::jsonb WHERE entity_id IN (1025, 1026);
UPDATE facts_json_heap SET analysis = '{"other": 9}'::jsonb WHERE entity_id IN (1025, 1026);
UPDATE facts_json SET analysis = NULL WHERE entity_id = 1027;
UPDATE facts_json_heap SET analysis = NULL WHERE entity_id = 1027;

SELECT (SELECT count(*) FROM facts_json WHERE analysis ? 'mapped') = (SELECT count(*) FROM facts_json_heap WHERE analysis ? 'mapped') AS delta_count_match,
	   sift_helpers.f2_same('SELECT entity_id FROM facts_json WHERE analysis ? ''mapped''', false) AS delta_bitmap_match;

RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_bitmapscan;
RESET sift.enable_agg;
RESET enable_nestloop;
DROP FUNCTION check_parity(text, bool);
DROP TABLE facts, facts_heap, facts_json, facts_json_heap;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test, pg_sift;
