-- Hybrid zero-decode L2 compaction (pass-through granules + dict inheritance + SIFT_PART_FLAG_BUILT tail)
-- and lock-free sparse bulk delete via SEC_TID_HASH.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse

-- 1. Hybrid L1+L2 compaction with pass-through granules and BUILT flag preserved on tail
CREATE TABLE events (
	entity_id bigint,
	event_date date,
	category text,
	tag text,
	payload jsonb,
	val int8
);
CREATE INDEX events_idx ON events
	USING sift_col (entity_id, event_date, category, tag, payload, val)
	WITH (key_order = 'entity_id, event_date');

INSERT INTO events
SELECT 1 + (i - 1) / 64,
       date '2025-01-01' + (i % 60),
       'cat_' || (i % 5),
       'tag_' || (i % 400),
       jsonb_build_object('k', 'v' || (i % 4), 'n', i % 10),
       i
FROM generate_series(1, 20000) i;
VACUUM (FREEZE) events;

-- Promote L1 -> L2 BUILT so dominant input is an L2 part
SELECT done AS l2_built_done
FROM sift._test_f2_compact('events_idx', 1, NULL,
	(SELECT array_agg(part_gen)::int8[] FROM sift._test_f2_parts('events_idx', 1, NULL)), false, false);
SELECT bool_and(level = 2) AS promoted_l2,
       bool_and((flags & 16) = 16) AS l2_has_built_flag
FROM sift._test_f2_parts('events_idx', 1, NULL);

-- Insert small overlapping delta at tail (entities 305..315) + delete 64 rows in granule 2 (entity 260)
INSERT INTO events
SELECT 305 + (i % 10),
       date '2025-02-15' + (i % 10),
       'cat_delta',
       'tag_new_' || (i % 50),
       jsonb_build_object('k', 'v_new', 'n', i),
       i
FROM generate_series(1, 200) i;
DELETE FROM events WHERE entity_id = 260;
VACUUM (FREEZE) events;

-- Compact L2 + L1 together via hybrid compaction (granules 0 and 1 pass through verbatim)
SELECT c.done,
       c.granules_copied > 0 AS used_passthrough,
       c.granules_written > c.granules_copied AS rewrote_dirty_slices,
       c.rows_out = (SELECT count(*) FROM events) AS rows_exact
FROM sift._test_f2_compact('events_idx', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts('events_idx', 1, NULL)),
	false, false) c;

SELECT count(*) <= 2 AS l2_bounded,
       bool_and(level = 2) AS all_l2,
       bool_and((flags & 16) = 16) AS built_flag_preserved
FROM sift._test_f2_parts('events_idx', 1, NULL);

SELECT sift._test_f2_plan('events_idx', 1, NULL) = '' AS no_recompaction_loop;
SELECT sift._test_f2_check_keys('events_idx') ~ ' exact$' AS keys_exact;
SELECT count(*) = 0 AS index_clean FROM sift.check('events_idx', true);

SELECT sift_helpers.f2_same('SELECT entity_id, category, tag, val FROM events WHERE entity_id BETWEEN 50 AND 315') AS range_parity,
       sift_helpers.f2_same('SELECT count(*), sum(val) FROM events WHERE category = ''cat_delta''') AS new_dict_parity,
       sift_helpers.f2_same('SELECT count(*) FROM events WHERE payload->>''k'' = ''v2''') AS jsonb_parity,
       sift_helpers.f2_same('SELECT category, count(*), sum(val) FROM events GROUP BY category ORDER BY category') AS agg_parity;

-- 2. >2 key-disjoint L2 parts consolidate cleanly with pass-through + code remap
CREATE TABLE entities (entity_id bigint, event_date date, label text, score float8);
CREATE INDEX entities_idx ON entities
	USING sift_col (entity_id, event_date, label, score)
	WITH (key_order = 'entity_id, event_date');

INSERT INTO entities
SELECT 1 + (i - 1) / 40, date '2025-03-01' + (i % 30), 'lbl_0_' || (i % 80), (i % 97) / 10.0
FROM generate_series(1, 8000) i;
VACUUM (FREEZE) entities;
SELECT done AS b0_l2 FROM sift._test_f2_compact('entities_idx', 1, NULL,
	(SELECT array_agg(part_gen)::int8[] FROM sift._test_f2_parts('entities_idx', 1, NULL) WHERE level < 2), false, false);

INSERT INTO entities
SELECT 10001 + (i - 1) / 40, date '2025-03-01' + (i % 30), 'lbl_1_' || (i % 80), (i % 97) / 10.0
FROM generate_series(1, 8000) i;
VACUUM (FREEZE) entities;
SELECT done AS b1_l2 FROM sift._test_f2_compact('entities_idx', 1, NULL,
	(SELECT array_agg(part_gen)::int8[] FROM sift._test_f2_parts('entities_idx', 1, NULL) WHERE level < 2), false, false);

INSERT INTO entities
SELECT 20001 + (i - 1) / 40, date '2025-03-01' + (i % 30), 'lbl_2_' || (i % 80), (i % 97) / 10.0
FROM generate_series(1, 8000) i;
VACUUM (FREEZE) entities;
SELECT done AS b2_l2 FROM sift._test_f2_compact('entities_idx', 1, NULL,
	(SELECT array_agg(part_gen)::int8[] FROM sift._test_f2_parts('entities_idx', 1, NULL) WHERE level < 2), false, false);

SELECT count(*) >= 2 AS has_multiple_parts FROM sift._test_f2_parts('entities_idx', 1, NULL);
SELECT sift._test_f2_plan('entities_idx', 1, NULL) <> '' AS plan_triggers_l2_consolidation;
SELECT done, granules_copied > 0 AS multi_l2_passthrough, rows_out = 24000 AS all_rows_kept
FROM sift._test_f2_compact('entities_idx', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts('entities_idx', 1, NULL)),
	false, false);
SELECT count(*) <= 2 AS l2_within_invariant FROM sift._test_f2_parts('entities_idx', 1, NULL);
SELECT sift_helpers.f2_same('SELECT count(*), sum(score)::bigint FROM entities WHERE label LIKE ''lbl_1_%''') AS remap_parity;
SELECT count(*) = 0 AS entities_clean FROM sift.check('entities_idx', true);

-- 3. Lock-free sparse bulk delete via SEC_TID_HASH
CREATE FUNCTION tid_hash_stats(bool) RETURNS text LANGUAGE C AS 'pg_sift', 'sift_test_f2_tid_hash_stats';
CREATE TABLE facts (id bigint PRIMARY KEY, entity_id int, event_date date, label text) USING sift_table;
SELECT sift.table_set_option('facts', 'key_order', 'entity_id, event_date') IS NOT NULL AS key_order_set;
INSERT INTO facts
SELECT i, i % 50, date '2025-01-01' + (i % 30), 'row_' || (i % 20)
FROM generate_series(1, 20000) i;
VACUUM (FREEZE) facts;

SELECT (SELECT bytes FROM sift.index_size_breakdown('facts') WHERE category = 'tid_index') > 1000 AS has_tid_hash;
SELECT tid_hash_stats(true) IS NOT NULL AS reset_stats;
DELETE FROM facts WHERE id % 200 = 0;
SELECT split_part(tid_hash_stats(false), ' ', 1)::bigint > 0 AS lockfree_probed_tid_hash;
SELECT count(*) = 19900 AS remaining_rows,
       sum(id) = 199000000 AS remaining_sum
FROM facts;
SELECT sum(dead_rows) = 100 AS exact_dead_rows FROM sift.parts('facts');
VACUUM facts;
SELECT count(*) = 19900 AS after_vac_rows,
       sum(id) = 199000000 AS after_vac_sum
FROM facts;
SELECT count(*) = 0 AS facts_clean FROM sift.check('facts', true);

DROP TABLE events, entities, facts;
DROP FUNCTION tid_hash_stats(bool);

SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=2048';
SET max_parallel_maintenance_workers = 0;
\pset format unaligned
CREATE TABLE events (id int PRIMARY KEY, v int, pad text) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, i, md5(i::text) FROM generate_series(1, 10000) i;
CREATE INDEX events_col ON events USING sift_col (id, v, pad) WITH (key_order = 'id', track_changes = 'id');
VACUUM (FREEZE) events;
UPDATE events SET v = -v WHERE id <= 1000;
SELECT bytes > 0 AS has_deltas FROM sift.index_size_breakdown('events_col') WHERE category = 'col_delta';
SELECT array_agg(part_gen ORDER BY part_gen) AS parts_before
FROM sift._test_f2_parts('events_col', 1, NULL) \gset
DO $$ BEGIN PERFORM sift.col_maintain('events_col'); END $$;
SELECT array_agg(part_gen ORDER BY part_gen) = :'parts_before'::bigint[] AS parts_unchanged
FROM sift._test_f2_parts('events_col', 1, NULL);
SELECT bytes > 0 AS patches_kept FROM sift.index_size_breakdown('events_col') WHERE category = 'col_delta';
SELECT sift_helpers.f2_same('SELECT id, v, pad FROM events WHERE v BETWEEN -10000 AND 10000') AS values_match;
SELECT done, granules_copied > 0 AS copied, granules_written > granules_copied AS rewritten, rows_out = 10000 AS rows_kept
FROM sift._test_f2_compact('events_col', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen) FROM sift._test_f2_parts('events_col', 1, NULL)), false, false);
SELECT bytes = 0 AS deltas_folded FROM sift.index_size_breakdown('events_col') WHERE category = 'col_delta';
SELECT sift_helpers.f2_same('SELECT id, v, pad FROM events WHERE v BETWEEN -10000 AND 10000') AS values_match;
SELECT count(*) = 0 AS index_clean FROM sift.check('events_col', true);

CREATE TABLE items (id int PRIMARY KEY, y float8, n numeric(10, 2), pad text) WITH (autovacuum_enabled = false);
INSERT INTO items
SELECT i, CASE WHEN i <= 1100 THEN -1 WHEN i = 1101 THEN 1 WHEN i = 10000 THEN 9
               WHEN i % 11 = 0 THEN 'NaN'::float8 WHEN i % 13 <> 0 THEN 3 END,
       CASE WHEN i <= 1100 THEN -2 WHEN i = 1101 THEN 2.50 WHEN i = 10000 THEN 8.75 WHEN i % 7 <> 0 THEN 4.25 END,
       md5(i::text)
FROM generate_series(1, 10000) i;
CREATE INDEX items_col ON items USING sift_col (id, y, n, pad) WITH (key_order = 'id', track_changes = 'id', sketches = 'kll(y, n)');
VACUUM (FREEZE) items;
DELETE FROM items WHERE id <= 1100;
SELECT sift._test_f2_compact_stats(true) IS NOT NULL AS stats_reset;
VACUUM items;
SELECT granules_copied > 0 AS copied, granules_reencoded > 0 AS rewritten FROM sift._test_f2_compact_stats();
SELECT bytes > 0 AS has_sketches FROM sift.index_size_breakdown('items_col') WHERE category = 'preagg';
SELECT sift.approx_quantiles('items_col', 'y', ARRAY[0, 0.5, 1]) =
       (SELECT percentile_disc(ARRAY[0, 0.5, 1]) WITHIN GROUP (ORDER BY y) FROM items WHERE y <> 'NaN') AS float_parity,
       sift.approx_quantiles('items_col', 'n', ARRAY[0, 0.5, 1]) =
       (SELECT percentile_disc(ARRAY[0, 0.5, 1]) WITHIN GROUP (ORDER BY n)::float8[] FROM items) AS numeric_parity;
SELECT sift_helpers.f2_same('SELECT id, y, n, pad FROM items WHERE id > 0') AS values_match;
SELECT count(*) = 0 AS index_clean FROM sift.check('items_col', true);

DROP TABLE items, events;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
