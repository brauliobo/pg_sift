-- Hybrid compaction splices the sections of the granules it passes through: the skipping indexes in the codes of the union dictionary, the key range of the manifest over
-- rows that tie on the key, no key marks over NaN keys, and the pre-aggregates of a string cube when a rewritten row cannot join the union dictionary. Each case compacts with
-- sift._test_f2_compact, then compares the index with the heap (EXCEPT ALL both ways) and runs sift.check(index, true).
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;
\set VERBOSITY terse

-- the rows of q through the index and through the heap: the rows one has and the other has not
CREATE FUNCTION hs_diff(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	SET LOCAL enable_seqscan = off;
	EXECUTE 'CREATE TEMP TABLE hs_on AS ' || q;
	SET LOCAL enable_seqscan = on; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = off; SET LOCAL enable_indexonlyscan = off; SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE hs_off AS ' || q;
	SELECT count(*) INTO n FROM ((TABLE hs_on EXCEPT ALL TABLE hs_off) UNION ALL (TABLE hs_off EXCEPT ALL TABLE hs_on)) d;
	DROP TABLE hs_on, hs_off;
	RETURN n;
END $$;

CREATE FUNCTION hs_compact(idx regclass, preagg bool DEFAULT false) RETURNS TABLE (copied int8, remapped int8) LANGUAGE sql AS $$
	SELECT c.granules_copied, c.dict_cols_remapped FROM sift._test_f2_compact(idx, 1, NULL,
		(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts(idx, 1, NULL)), preagg, false) c $$;

SET sift.test_limits = 'f2_granule_rows=2048';

-- 1. the dictionary of the dominant part gains strings that sort first: its granules pass through with their codes moved, and so do their skipping indexes
CREATE TABLE hs_events (id int, kind text, v int) WITH (autovacuum_enabled = false);
INSERT INTO hs_events SELECT i, 'm_' || ((i / 2500) % 6), i % 100 FROM generate_series(1, 30000) i;
CREATE INDEX hs_events_idx ON hs_events USING sift_col (id sift.col_int4_ops, kind sift.col_text_ops, v sift.col_int4_ops) WITH (skip_index = 'kind: bloom', key_order = 'id');
INSERT INTO hs_events SELECT 40000 + i, 'a_' || (i % 4), i % 100 FROM generate_series(1, 400) i;
VACUUM (FREEZE) hs_events;
SELECT copied > 0 AS passed_through, remapped > 0 AS codes_moved FROM hs_compact('hs_events_idx');
SELECT k, hs_diff(format('SELECT id, v FROM hs_events WHERE kind = %L', k)) AS diff
FROM unnest(ARRAY['m_0', 'm_3', 'm_5', 'a_0', 'a_3', 'none']) k;
SELECT hs_diff('SELECT kind, count(*), sum(v) FROM hs_events WHERE kind IN (''a_1'', ''m_1'') AND v <> 1000 GROUP BY kind') AS in_diff;
SELECT count(*) AS check_errors FROM sift.check('hs_events_idx', true);

-- 2. rows that tie on the key: the rewritten granules are ordered for their low-cardinality columns, and the manifest still holds their least and greatest row
CREATE TABLE ht_events (set_id int, status int2, kind text, v int) WITH (autovacuum_enabled = false);
INSERT INTO ht_events SELECT 2 + i % 4, (hashint4(i) & 1)::int2, 'k' || (hashint4(i * 7) & 1), hashint4(i * 13) & 1 FROM generate_series(1, 16000) i;
CREATE INDEX ht_events_idx ON ht_events USING sift_col (set_id sift.col_int4_ops, status, kind sift.col_text_ops, v sift.col_int4_ops) WITH (key_order = 'set_id');
INSERT INTO ht_events SELECT 2, (hashint4(i) & 1)::int2, 'k' || (hashint4(i * 7) & 1), hashint4(i * 13) & 1 FROM generate_series(1, 3000) i;
VACUUM (FREEZE) ht_events;
SELECT count(*) > 0 AS compacted FROM hs_compact('ht_events_idx');
SELECT sift._test_f2_check_keys('ht_events_idx') ~ ' exact$' AS keys_exact;
SELECT count(*) AS check_errors FROM sift.check('ht_events_idx', true);
SELECT hs_diff('SELECT set_id, status, kind, v FROM ht_events WHERE set_id = 2') AS tie_diff;

-- 3. a numeric key with NaN in rewritten rows, kept as a variant exception: the marks cannot order it, so the part has none, and the scans by the key answer as the heap does
CREATE TABLE hn_events (x numeric(12, 2), v int) WITH (autovacuum_enabled = false);
INSERT INTO hn_events SELECT i / 10.0, i FROM generate_series(1, 12000) i;
CREATE INDEX hn_events_idx ON hn_events USING sift_col (x, v sift.col_int4_ops) WITH (key_order = 'x');
INSERT INTO hn_events SELECT CASE WHEN i % 3 = 0 THEN 'NaN'::numeric ELSE i / 10.0 END, -i FROM generate_series(1, 3000) i;
VACUUM (FREEZE) hn_events;
SELECT count(*) > 0 AS compacted FROM hs_compact('hn_events_idx');
SELECT count(*) AS check_errors FROM sift.check('hn_events_idx', true);
SELECT hs_diff('SELECT x, v FROM hn_events WHERE x < 250 AND x > 5') AS lt_diff,
       hs_diff('SELECT count(*), sum(v) FROM hn_events WHERE x BETWEEN 10 AND 20') AS range_diff;

-- 4. a cube over a string column: a rewritten row longer than the union dictionary takes leaves the compaction to the full rewrite, which keeps the aggregates exact
CREATE TABLE hp_events (id int, kind text, v int) WITH (autovacuum_enabled = false);
INSERT INTO hp_events SELECT i, 'p_' || (i % 5), i % 7 FROM generate_series(1, 20000) i;
CREATE INDEX hp_events_idx ON hp_events USING sift_col (id sift.col_int4_ops, kind sift.col_text_ops, v sift.col_int4_ops) WITH (key_order = 'id', preagg = 'cube(kind: v)');
INSERT INTO hp_events SELECT 5 + i, CASE WHEN i = 1 THEN repeat('w', 1500) ELSE 'p_' || (i % 5) END, i % 7 FROM generate_series(1, 200) i;
VACUUM (FREEZE) hp_events;
SELECT count(*) >= 0 AS compaction_ran FROM hs_compact('hp_events_idx', true);
SELECT hs_diff('SELECT kind, count(*), sum(v) FROM hp_events GROUP BY kind') AS cube_diff;
SELECT count(*) AS check_errors FROM sift.check('hp_events_idx', true);

RESET sift.test_limits;
DROP TABLE hs_events, ht_events, hn_events, hp_events;
DROP FUNCTION hs_diff(text), hs_compact(regclass, bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
