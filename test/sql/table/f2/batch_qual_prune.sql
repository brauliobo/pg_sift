-- A WHERE clause on a sift_table that the batches decide (a text = or IN, a C-ordered text range, any numeric comparison, lower(text), a shredded JSON key = ANY or bool) prunes the granules and
-- the parts whose zone map, dictionary or skip index rules it out, as a scan key of an index would: the batch qual still decides every row read. Every answer is the one of sift.enable_agg = off;
-- a NaN or an infinity, a Turkic or non-ASCII lower(), and a cast the batches evaluate over the document prune nothing they could match.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE DOMAIN d_text AS text;
-- 16 granules of 8,192 rows: granule g holds status s<g>, code c<g>, amounts g * 100 + a fraction and documents of key n = g; the label of a few rows of granule 12 starts with the
-- Kelvin sign, which lower() folds to k: the part that holds them is read for any lower(label) constant
CREATE TABLE events (id int, status text, code text COLLATE "C", label text COLLATE "und-x-icu", tlabel text COLLATE "tr-x-icu", amt numeric(12,2), raw numeric, doc jsonb)
	USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('events', 'key_order', 'id') IS NOT NULL AS key_order_set;
SELECT sift.table_set_option('events', 'skip_index', 'status: bloom') IS NOT NULL AS skip_index_set;
SELECT sift.table_set_paths('events', 'doc', 'doc->n int4, doc->f float8, doc->b bool, doc->t text') IS NOT NULL AS paths_set;
INSERT INTO events SELECT i, 's' || g, 'c' || lpad(g::text, 2, '0'),
	CASE WHEN i BETWEEN 100000 AND 100009 THEN U&'\212Aey' || g WHEN i % 37 = 0 THEN 'KEY' || g ELSE 'key' || g END,
	CASE WHEN i % 41 = 0 THEN 'ITEM' || g ELSE 'item' || g END,
	CASE WHEN i IN (40000, 40001) THEN 'NaN' WHEN i % 89 = 0 THEN NULL ELSE g * 100 + (i % 7) / 4.0 END,
	CASE WHEN i = 70000 THEN 'NaN' WHEN i = 90000 THEN 'Infinity' WHEN i = 100000 THEN '-Infinity' ELSE g * 1.5 + (i % 3) / 1000.0 END,
	jsonb_build_object('n', g, 'f', g + 0.5, 'b', g % 2 = 0, 't', 't' || g, 'd', (date '2026-01-01' + g)::text)
-- 131,072 rows: the bulk insert writes two parts of 65,536, so a part whose dictionary or skip index rules a clause out is pruned whole while the other is read
FROM generate_series(0, 131071) i, LATERAL (SELECT i / 8192 AS g) x;
VACUUM (FREEZE, ANALYZE) events;

-- The granules Sift Aggregate reads for a statement (scanned or answered from their stored aggregates)
CREATE FUNCTION pg_temp.granules(stmt text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE l text; n int;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || stmt LOOP
		IF l ~ '^\s*Granules: ' THEN
			n := substring(l from '(\d+) scanned')::int + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0);
		END IF;
	END LOOP;
	RETURN n;
END $$;
-- ... for a WHERE clause on events, and whether its answer is the one of PostgreSQL's own scan
CREATE FUNCTION pg_temp.prune(w text, OUT scanned int, OUT same bool) LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	scanned := pg_temp.granules('SELECT count(*), sum(id) FROM events WHERE ' || w);
	EXECUTE 'SELECT count(*) || '':'' || coalesce(sum(id), 0) FROM events WHERE ' || w INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT count(*) || '':'' || coalesce(sum(id), 0) FROM events WHERE ' || w INTO b;
	same := a = b;
END $$;
SELECT scanned AS full_scan FROM pg_temp.prune('id % 2 >= 0') \gset
SELECT :full_scan >= 16 AS reads_every_granule;

CREATE TEMP TABLE q (n int, prunes bool, w text);
INSERT INTO q VALUES
	(1, true, 'status = ''s5'''),
	(2, true, 'status IN (''s5'', ''s9'')'),
	(3, true, 'status = ANY (ARRAY[''s12''])'),
	(5, true, 'code < ''c03'''),
	(6, true, 'code >= ''c14'''),
	(7, true, 'code BETWEEN ''c06'' AND ''c07'''),
	(8, true, 'amt > 1000.00'),
	(9, true, 'amt >= 1400'),
	(10, true, 'amt < 300'),
	(11, true, 'amt <= 300.25'),
	(12, true, 'amt = 500.25'),
	(13, true, 'amt = 500.255'),
	(14, true, 'amt BETWEEN 600 AND 700.5'),
	(15, true, 'amt IN (500.25, 900.5, 1e12)'),
	(16, true, 'amt > 99999999'),
	(17, false, 'amt = ''NaN'''),
	(18, false, 'amt >= ''NaN'''),
	(19, false, 'amt IN (500.255, ''NaN'')'),
	(20, false, 'amt <> 500.25'),
	(21, false, 'raw > 20'),
	(22, false, 'raw >= ''Infinity'''),
	(23, false, 'raw <= ''-Infinity'''),
	(24, true, 'lower(label) = ''key12'''),
	(25, true, 'lower(label) IN (''key12'', ''key13'')'),
	(26, false, 'lower(label) = ''key5'''),
	(27, false, 'lower(label) = U&''\212Aey3'''),
	(28, false, 'lower(tlabel) = ''item5'''),
	(29, true, '(doc->>''n'')::int IN (3, 4)'),
	(30, true, '(doc->>''n'')::int = ANY (ARRAY[12, 13])'),
	(31, true, '(doc->>''n'')::bigint > 13'),
	(32, true, '(doc->>''f'')::float8 IN (3.5, 9.5)'),
	(33, true, '(doc->>''b'')::bool'),
	(34, false, '(doc->>''n'')::numeric = 3'),
	(35, false, '(doc->>''d'')::date = date ''2026-01-04'''),
	(36, true, 'status = ANY (''{s5,s9}''::d_text[])'),
	(37, true, 'status = ''s5''::d_text');
SELECT n, w, scanned < :full_scan AS pruned, same FROM q, pg_temp.prune(q.w) ORDER BY n;
-- the clauses pruned where they should, and nothing else did
SELECT count(*) FILTER (WHERE (scanned < :full_scan) <> prunes) AS unexpected, bool_and(same) AS all_same FROM q, pg_temp.prune(q.w);

-- a parameter of a generic plan prunes the same, from its value when the scan starts
SET plan_cache_mode = force_generic_plan;
PREPARE by_status(text) AS SELECT count(*), sum(id) FROM events WHERE status = $1;
PREPARE by_amt(numeric) AS SELECT count(*), sum(id) FROM events WHERE amt >= $1;
EXECUTE by_status('s7');
EXECUTE by_amt(1450);
EXECUTE by_amt('NaN');
SELECT pg_temp.granules('EXECUTE by_status(''s7'')') < :full_scan AS status_param_pruned, pg_temp.granules('EXECUTE by_amt(1450)') < :full_scan AS amt_param_pruned,
	pg_temp.granules('EXECUTE by_amt(''NaN'')') = :full_scan AS nan_param_reads_all;
RESET plan_cache_mode;
SET sift.enable_agg = off;
SELECT count(*), sum(id) FROM events WHERE status = 's7';
SELECT count(*), sum(id) FROM events WHERE amt >= 1450;
SELECT count(*), sum(id) FROM events WHERE amt >= 'NaN';
RESET sift.enable_agg;

-- a C-ordered text range of a sift_col index is a batch qual too: the dictionary of its one part rules the part out for a range below every code, and the answers are the heap's
CREATE TABLE heap_events AS SELECT id, code, amt FROM events;
CREATE INDEX heap_events_col ON heap_events USING sift_col (id, code, amt) WITH (key_order = 'id');
VACUUM (FREEZE, ANALYZE) heap_events;
SET sift.enable_agg = on;
SELECT coalesce(pg_temp.granules('SELECT count(*), sum(id) FROM heap_events WHERE code < ''c00'''), 0) AS index_range_granules;
SELECT count(*), sum(id) FROM heap_events WHERE code < 'c03';
SELECT count(*), sum(id) FROM heap_events WHERE code BETWEEN 'c06' AND 'c07' AND amt > 650;
SET sift.enable_agg = off;
SELECT count(*), sum(id) FROM heap_events WHERE code < 'c03';
SELECT count(*), sum(id) FROM heap_events WHERE code BETWEEN 'c06' AND 'c07' AND amt > 650;
RESET sift.enable_agg;

-- a wide text of a sift_table is held outside its granule (SIFT_COLTAG_WIDE_BLOB): an equality or IN list tests the bytes of the value, not of its datum header
CREATE TABLE wide (id int PRIMARY KEY, big text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO wide SELECT i, CASE WHEN i % 10 = 0 THEN repeat(md5(i::text), 400) ELSE 'short' || i END FROM generate_series(1, 2000) i;
UPDATE wide SET big = repeat('z', 20000) WHERE id <= 50;
SET sift.enable_agg = on;
SELECT count(*), sum(id) FROM wide WHERE big = repeat('z', 20000);
SELECT count(*), sum(id) FROM wide WHERE big IN (repeat(md5('70'), 400), 'short71');
SET sift.enable_agg = off;
SELECT count(*), sum(id) FROM wide WHERE big = repeat('z', 20000);
SELECT count(*), sum(id) FROM wide WHERE big IN (repeat(md5('70'), 400), 'short71');
RESET sift.enable_agg;

-- a float4 cast of a float8 leaf is the float4 of the document's text, which the leaf widened from no float4 constant decides: 0.1 is no binary32, so every granule is read for it
CREATE TABLE fdocs (id int, doc jsonb) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('fdocs', 'key_order', 'id') IS NOT NULL AS key_order_set;
SELECT sift.table_set_paths('fdocs', 'doc', 'doc->f float8') IS NOT NULL AS paths_set;
INSERT INTO fdocs SELECT i, jsonb_build_object('f', (i / 8192) / 10.0) FROM generate_series(0, 32767) i;
VACUUM (FREEZE, ANALYZE) fdocs;
CREATE FUNCTION pg_temp.fsame(w text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'SELECT count(*) || '':'' || coalesce(sum(id), 0) FROM fdocs WHERE ' || w INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT count(*) || '':'' || coalesce(sum(id), 0) FROM fdocs WHERE ' || w INTO b;
	RETURN a || CASE WHEN a = b THEN ' same' ELSE ' DIFFERENT ' || b END;
END $$;
SELECT w, pg_temp.fsame(w) FROM (VALUES
	('(doc->>''f'')::float4 = 0.1::float4'),
	('(doc->>''f'')::float4 = ANY (ARRAY[0.1::float4, 0.2::float4])'),
	('(doc->>''f'')::float4 < 0.1::float4'),
	('(doc->>''f'')::float4 >= 0.1::float4'),
	('(doc->>''f'')::float4 <= 0.3::float4'),
	('(doc->>''f'')::float8 = 0.1')) x(w);

DROP TABLE events, heap_events, wide, fdocs;
DROP DOMAIN d_text;
