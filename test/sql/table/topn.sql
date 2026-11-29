-- ORDER BY <columns> LIMIT n on a sift_table (docs/COL-SEARCH.md, "Top-N"): the filters, the match set of a text search and the sort columns
-- are read from the column units and the write buffers, the table only for the n rows of the result. Every query runs twice, the plain plan as
-- the reference (sift.enable_agg off) and the pushed one, and the rows are compared in order: after the build and after each kind of write.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;

-- pad makes a superblock hold about 1000 rows: 24000 rows are about 24 superblocks, more than a window of the visit order
CREATE TABLE ct (id serial, store int, status text, amount numeric(10,2), placed date, ts timestamp, seq int, f float8, memo text,
				 pad text DEFAULT repeat('x', 1500)) USING sift_table;
CREATE FUNCTION ct_words(seed int) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT sift_helpers.words_from_seed_list(seed) $$;
INSERT INTO ct (store, status, amount, placed, ts, seq, f, memo)
SELECT 1 + (hashint4(i) & 2147483647) % 40,
	   CASE WHEN i % 23 = 0 THEN NULL ELSE (ARRAY['paid','shipped','delivered','cancelled'])[1 + (hashint4(i + 7) & 2147483647) % 4] END,
	   CASE WHEN i % 997 = 0 THEN 'NaN'::numeric WHEN i % 29 = 0 THEN NULL ELSE ((hashint4(i + 3) & 2147483647) % 30000)::numeric / 100 END,
	   CASE WHEN i % 31 = 0 THEN NULL ELSE date '2024-01-01' + (hashint4(i + 5) & 2147483647) % 700 END,
	   timestamp '2024-01-01' + (hashint4(i + 11) & 2147483647) % 60000000 * interval '1 second',
	   i * 3,
	   CASE WHEN i % 991 = 0 THEN 'NaN'::float8 WHEN i % 37 = 0 THEN NULL WHEN i % 41 = 0 THEN -0.0 ELSE ((hashint4(i + 13) & 2147483647) % 100000) / 7.0 END,
	   CASE WHEN i % 41 = 0 THEN NULL ELSE ct_words(i) END
FROM generate_series(1, 24000) i;
SET client_min_messages = warning;
CREATE INDEX ct_bm ON ct USING sift (memo);
RESET client_min_messages;
VACUUM (ANALYZE) ct;

CREATE FUNCTION ct_mode(pushed bool) RETURNS void LANGUAGE sql AS $$ SELECT sift_helpers.agg_mode(pushed) $$;
CREATE FUNCTION ct_plan(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE plan text := ''; line text;
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP plan := plan || line || E'\n'; END LOOP;
	RETURN CASE WHEN plan ~ 'Row Bound: ' THEN 'top-n' ELSE 'other' END;
END $$;

-- 'same' / 'DIFFERENT' (the rows and their order), '+topn' when the pushed plan is the top-N scan, and the rows. The pushed plan is forced (sift.agg_force), so that every
-- statement the top-N serves is compared on it whatever its price; which plan the planner picks is asked by ct_plan.
CREATE FUNCTION ct_check(q text, arg text DEFAULT NULL) RETURNS text LANGUAGE plpgsql AS $$
DECLARE n bigint; plan text := ''; line text; res text;
BEGIN
	DROP TABLE IF EXISTS ct_a, ct_b;
	PERFORM ct_mode(true);
	PERFORM sift_helpers.set_arm(true, true);
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q USING arg LOOP plan := plan || line || E'\n'; END LOOP;
	EXECUTE 'CREATE TEMP TABLE ct_a AS SELECT row_number() OVER () AS pos, row_to_json(x)::text AS r FROM (' || q || ') x' USING arg;
	PERFORM ct_mode(false);
	EXECUTE 'CREATE TEMP TABLE ct_b AS SELECT row_number() OVER () AS pos, row_to_json(x)::text AS r FROM (' || q || ') x' USING arg;
	SELECT count(*) INTO n FROM ((SELECT pos, r FROM ct_a EXCEPT ALL SELECT pos, r FROM ct_b) UNION ALL (SELECT pos, r FROM ct_b EXCEPT ALL SELECT pos, r FROM ct_a)) d;
	res := CASE WHEN n = 0 THEN 'same' ELSE 'DIFFERENT' END;
	RETURN res || CASE WHEN plan ~ 'Row Bound: ' THEN '+topn' ELSE '' END || ' ' || (SELECT count(*) FROM ct_b);
END $$;

-- one number of the EXPLAIN ANALYZE of the pushed plan
CREATE FUNCTION ct_stat(q text, field text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	PERFORM ct_mode(true);
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO j;
	RETURN jsonb_path_query_first(j, format('$.**.%I', field)::jsonpath)::bigint;
END $$;

CREATE TABLE ct_q (tag text PRIMARY KEY, q text NOT NULL);
INSERT INTO ct_q VALUES
	('newest',     $q$SELECT id, ts, memo FROM ct WHERE memo @@> 'gift' ORDER BY ts DESC, id DESC LIMIT 10$q$),
	('oldest',     $q$SELECT id, ts, memo FROM ct WHERE memo @@> 'gift' ORDER BY ts, id LIMIT 7$q$),
	('filters',    $q$SELECT id, ts, amount FROM ct WHERE memo @@> 'cable wire' AND status = 'paid' AND store > 10 AND placed > date '2024-06-01' ORDER BY ts DESC, id LIMIT 12$q$),
	('offset',     $q$SELECT id, ts FROM ct WHERE memo @@> 'express OR pickup' ORDER BY ts DESC, id DESC LIMIT 5 OFFSET 7$q$),
	('date_desc',  $q$SELECT id, placed FROM ct WHERE memo @@> 'late' ORDER BY placed DESC, id LIMIT 15$q$),
	('date_nl',    $q$SELECT id, placed FROM ct WHERE memo @@> 'late' ORDER BY placed DESC NULLS LAST, id LIMIT 15$q$),
	('date_nf',    $q$SELECT id, placed FROM ct WHERE memo @@> 'late' ORDER BY placed NULLS FIRST, id LIMIT 15$q$),
	('date_asc',   $q$SELECT id, placed FROM ct WHERE memo @@> 'late' ORDER BY placed, id LIMIT 15$q$),
	('num_desc',   $q$SELECT id, amount FROM ct WHERE memo @@> 'refund' ORDER BY amount DESC, id LIMIT 20$q$),
	('num_asc',    $q$SELECT id, amount FROM ct WHERE memo @@> 'refund' ORDER BY amount, id LIMIT 20$q$),
	('num_nan',    $q$SELECT id, amount FROM ct ORDER BY amount DESC NULLS LAST, id LIMIT 30$q$),
	('float_desc', $q$SELECT id, f FROM ct WHERE memo @@> 'size' ORDER BY f DESC, id LIMIT 9$q$),
	('float_asc',  $q$SELECT id, f FROM ct WHERE memo @@> 'size' ORDER BY f, id LIMIT 9$q$),
	('float_all',  $q$SELECT id, f FROM ct ORDER BY f DESC NULLS LAST, id LIMIT 40$q$),
	('two_keys',   $q$SELECT id, store, amount FROM ct WHERE memo @@> 'box' ORDER BY store DESC, amount, id LIMIT 25$q$),
	('three_keys', $q$SELECT id, store, status FROM ct WHERE memo @@> 'box OR wire' ORDER BY store, placed DESC, id DESC LIMIT 25$q$),
	('no_search',  $q$SELECT id, ts FROM ct WHERE status = 'shipped' AND store < 10 ORDER BY ts DESC, id DESC LIMIT 10$q$),
	('no_filter',  $q$SELECT id, ts FROM ct ORDER BY ts DESC, id DESC LIMIT 10$q$),
	('id_desc',    $q$SELECT id FROM ct WHERE memo @@> 'wire' ORDER BY id DESC LIMIT 6$q$),
	('phrase',     $q$SELECT id, ts FROM ct WHERE memo @@> '"cable wire"' ORDER BY ts DESC, id LIMIT 10$q$),
	('prefix',     $q$SELECT id, ts FROM ct WHERE memo @@> 'exch*' ORDER BY ts, id LIMIT 10$q$),
	('fuzzy',      $q$SELECT id, ts FROM ct WHERE memo @@> 'wiree~1' ORDER BY ts, id LIMIT 10$q$),
	('boolean',    $q$SELECT id, ts FROM ct WHERE memo @@> '(damaged OR broken) AND NOT refund' ORDER BY ts DESC, id LIMIT 10$q$),
	('none',       $q$SELECT id, ts FROM ct WHERE memo @@> 'zzzzzz' ORDER BY ts DESC, id LIMIT 10$q$),
	('few',        $q$SELECT id, ts FROM ct WHERE memo @@> 'gift' AND store = 3 AND status = 'paid' ORDER BY ts DESC, id LIMIT 5000$q$),
	('expr_out',   $q$SELECT id, upper(memo) AS m, amount * 2 AS a2 FROM ct WHERE memo @@> 'perfect' ORDER BY seq DESC LIMIT 8$q$),
	('junk_key',   $q$SELECT memo FROM ct WHERE memo @@> 'perfect' ORDER BY seq DESC LIMIT 8$q$),
	('seq_desc',   $q$SELECT id, seq FROM ct WHERE memo @@> 'thanks' ORDER BY seq DESC LIMIT 10$q$),
	('seq_asc',    $q$SELECT id, seq FROM ct WHERE memo @@> 'thanks' ORDER BY seq LIMIT 10$q$),
	('seq_plain',  $q$SELECT id, seq FROM ct WHERE status = 'paid' ORDER BY seq DESC LIMIT 10$q$),
	('text_key',   $q$SELECT id, status FROM ct WHERE memo @@> 'gift' ORDER BY status, id LIMIT 10$q$),
	('col_or',     $q$SELECT id, ts FROM ct WHERE (status = 'paid' OR store < 10) AND memo @@> 'wire' ORDER BY ts, id LIMIT 10$q$),
	('in_or',      $q$SELECT id, ts FROM ct WHERE memo @@> 'wire' OR status = 'paid' ORDER BY ts, id LIMIT 10$q$);

CREATE FUNCTION ct_stage(name text) RETURNS TABLE (stage text, results text) LANGUAGE sql AS $$
	SELECT name, string_agg(tag || '=' || ct_check(q), E'\n' ORDER BY tag COLLATE "C") FROM ct_q $$;

SELECT * FROM ct_stage('build');
SET sift.test_search_chunk_sbs = 1;
SELECT * FROM ct_stage('chunks of one superblock');
RESET sift.test_search_chunk_sbs;
SELECT ct_check('SELECT id, ts FROM ct WHERE memo @@> $1 ORDER BY ts DESC, id LIMIT 10', 'cable wire') AS param;
SELECT ct_check('SELECT id, ts FROM ct WHERE memo @@> $1 ORDER BY ts DESC, id LIMIT 10') AS param_null;
SELECT ct_check('SELECT id, ts FROM ct WHERE memo @@> ''gift'' ORDER BY ts DESC, id LIMIT 10 OFFSET 3') AS offset_lit;

-- the search matches many rows, and a row Top-N of a Format 2.0 table reads the granules best first by the zones of its first sort column, so that the heap of the best
-- rows rules the others out. The random timestamps have a higher bound in each granule from rows with no memo, which the text search never returns.
SELECT ct_stat(q, 'Candidate Tuple IDs') > 100 AS many_matches
FROM (SELECT $q$SELECT id, ts, memo FROM ct WHERE memo @@> 'gift' ORDER BY ts DESC, id DESC LIMIT 10$q$ AS q) x;
BEGIN;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', true); END IF; END $$;
CREATE TABLE ct2 (LIKE ct INCLUDING DEFAULTS) USING sift_table;
INSERT INTO ct2
SELECT id, store, status, amount, placed, CASE WHEN memo IS NULL THEN timestamp '2027-01-01' ELSE ts END, seq, f, memo, pad
FROM ct ORDER BY id;
SET LOCAL client_min_messages = warning;
CREATE INDEX ct2_bm ON ct2 USING sift (memo);
COMMIT;
VACUUM (ANALYZE) ct2;
CREATE FUNCTION ct_granules(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	PERFORM ct_mode(true);
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO j;
	RETURN jsonb_path_query_first(j, '$.**."Granules"."Scanned"')::bigint;
END $$;
SELECT ct_granules(q) < g AS skipped_desc FROM (SELECT $q$SELECT id, seq FROM ct2 WHERE memo @@> 'thanks' ORDER BY seq DESC LIMIT 10$q$ AS q) x, (SELECT sum(granules) AS g FROM sift.parts('ct2')) t;
SELECT ct_granules(q) < g AS skipped_asc FROM (SELECT $q$SELECT id, seq FROM ct2 WHERE memo @@> 'thanks' ORDER BY seq LIMIT 10$q$ AS q) x, (SELECT sum(granules) AS g FROM sift.parts('ct2')) t;
SELECT ct_granules(q) = g AS none_skipped_when_random, ct_check(q) AS random_rows
FROM (SELECT $q$SELECT id, ts FROM ct2 WHERE memo @@> 'gift' ORDER BY ts DESC, id DESC LIMIT 10$q$ AS q) x,
     (SELECT sum(granules) AS g FROM sift.parts('ct2')) t;
SELECT ct_granules('SELECT id FROM ct2 WHERE memo @@> ''fast'' ORDER BY id DESC LIMIT 10') BETWEEN 1 AND g - 1 AS id_skipped_desc,
	   ct_granules('SELECT id FROM ct2 WHERE memo @@> ''fast'' ORDER BY id LIMIT 10') BETWEEN 1 AND g - 1 AS id_skipped_asc
FROM (SELECT sum(granules) AS g FROM sift.parts('ct2')) t;
SELECT ct_check('SELECT id, seq FROM ct2 WHERE memo @@> ''thanks'' ORDER BY seq DESC LIMIT 10') AS ct2_desc,
	   ct_check('SELECT id, ts FROM ct2 WHERE status = ''paid'' ORDER BY ts, id LIMIT 10') AS ct2_asc;
UPDATE ct2 SET seq = 1000000 WHERE id = 1;
SELECT ct_check('SELECT id, seq FROM ct2 ORDER BY seq DESC LIMIT 10') AS ct2_patched_winner;
DROP FUNCTION ct_granules(text);
DROP TABLE ct2;

-- the GUC
SELECT ct_plan('SELECT id, ts FROM ct WHERE memo @@> ''gift'' ORDER BY ts DESC, id LIMIT 10') = 'top-n' AS topn_when_on;
SET sift.enable_agg = off;
SELECT ct_plan('SELECT id, ts FROM ct WHERE memo @@> ''gift'' ORDER BY ts DESC, id LIMIT 10') <> 'top-n' AS no_topn_when_off;
RESET sift.enable_agg;
SET sift.agg_force = on;
SELECT ct_plan('SELECT id, ts, memo FROM ct WHERE memo @@> ''gift'' ORDER BY ts DESC, id DESC LIMIT 10') = 'top-n' AS topn_when_forced;
RESET sift.agg_force;

-- inserts land in the write buffer of the table, unvacuumed
INSERT INTO ct (store, status, amount, placed, ts, seq, f, memo)
SELECT 1 + (hashint4(i) & 2147483647) % 40, (ARRAY['paid','shipped'])[1 + i % 2], 20 + i % 90, date '2025-06-01' + i % 20,
	   timestamp '2025-01-01' + i * interval '1 minute', 100000 + i, i / 3.0, ct_words(i + 100000)
FROM generate_series(1, 2000) i;
SELECT * FROM ct_stage('insert');

-- updates make new versions (new TIDs, new text); the old ones are dead but not vacuumed
UPDATE ct SET memo = memo || ' wire' WHERE id % 9 = 0;
UPDATE ct SET status = 'paid', ts = ts + interval '3 days' WHERE id % 10 = 0;
SELECT * FROM ct_stage('update');

DELETE FROM ct WHERE id % 13 = 0;
SELECT * FROM ct_stage('delete');

-- rows of this transaction are seen by this transaction only; a rolled back insert is seen by nobody
BEGIN;
INSERT INTO ct (store, status, amount, placed, ts, seq, f, memo)
SELECT 1, 'paid', 500 + i, date '2026-01-01', timestamp '2027-01-01' + i * interval '1 second', 900000 + i, i, 'cable wire broken box gift thanks perfect' FROM generate_series(1, 30) i;
DELETE FROM ct WHERE id % 17 = 0;
SELECT * FROM ct_stage('own');
ROLLBACK;
SELECT * FROM ct_stage('rollback');

-- the same after VACUUM
VACUUM ct;
SELECT * FROM ct_stage('vacuum');

-- workers do not change the plan of a top-N
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT * FROM ct_stage('workers');
RESET max_parallel_workers_per_gather;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;

-- columns added later: the older segments have none of the sort column (null, or the constant of the default), the newer ones have it
ALTER TABLE ct ADD COLUMN z int;
ALTER TABLE ct ADD COLUMN w int DEFAULT 5;
INSERT INTO ct (store, status, ts, seq, z, w, memo)
SELECT 1 + i % 40, (ARRAY['paid','shipped'])[1 + i % 2], timestamp '2026-01-01' + i * interval '1 minute', 300000 + i, (hashint4(i) & 2147483647) % 500, i % 4, ct_words(i + 200000)
FROM generate_series(1, 3000) i;
INSERT INTO ct_q VALUES
	('added_z',    $q$SELECT id, z FROM ct ORDER BY z DESC NULLS LAST, id LIMIT 10$q$),
	('added_z_nf', $q$SELECT id, z FROM ct ORDER BY z NULLS FIRST, id LIMIT 10$q$),
	('added_w',    $q$SELECT id, w FROM ct WHERE status = 'paid' ORDER BY w DESC, id LIMIT 10$q$),
	('added_w_s',  $q$SELECT id, w, ts FROM ct WHERE memo @@> 'gift' ORDER BY w, ts DESC, id LIMIT 10$q$);
SELECT * FROM ct_stage('added columns');
VACUUM ct;
SELECT * FROM ct_stage('added columns, vacuumed');

DROP TABLE ct_q, ct;
DROP FUNCTION ct_plan(text), ct_words(int), ct_mode(bool), ct_check(text, text), ct_stat(text, text), ct_stage(text);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift;
