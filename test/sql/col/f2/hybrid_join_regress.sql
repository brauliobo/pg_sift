-- Batch 17B regressions: C2 (multi-epoch hybrid dict string ownership), C14 (joined part
-- SIFT_PART_EXT_TID_HASH preservation), H6b (SEC_VERS SiftPartBuf), T3-9 (lazy per-granule
-- dict-code remap), and T3-10 (sorted excs/rz cursors + classify_granules backward sweep).
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse

-- 1. C2: Multi-epoch time_slice hybrid compaction where epoch-0 rewrite introduces brand-new
--    dictionary strings before epoch-1 emits SEC_DICTS (must never read freed epoch-0 rb bytes).
CREATE TABLE ep_events (
	entity_id bigint,
	event_date date,
	category text,
	val int8
);
INSERT INTO ep_events
SELECT 1 + (i - 1) / 40,
       CASE WHEN i % 2 = 0 THEN date '2024-06-01' ELSE date '2024-09-01' END + (i % 15),
       'base_cat_' || (i % 6),
       i
FROM generate_series(1, 24000) i;
CREATE INDEX ep_events_idx ON ep_events
	USING sift_col (entity_id, event_date, category, val)
	WITH (key_order = 'entity_id, event_date', time_slice = '1 month');

-- Insert deltas into BOTH epochs with many distinct new dict strings so epoch-0 rb allocates
-- dedicated string arena chunks that get freed before epoch-1 encodes & writes SEC_DICTS.
INSERT INTO ep_events
SELECT 590 + (i % 10),
       date '2024-06-20' + (i % 5),
       'ep0_fresh_dict_entry_payload_' || lpad((i % 200)::text, 4, '0'),
       100000 + i
FROM generate_series(1, 800) i;
INSERT INTO ep_events
SELECT 590 + (i % 10),
       date '2024-09-20' + (i % 5),
       'ep1_fresh_dict_entry_payload_' || lpad((i % 200)::text, 4, '0'),
       200000 + i
FROM generate_series(1, 800) i;
VACUUM (FREEZE) ep_events;

SELECT c.done,
       c.granules_copied > 0 AS c2_used_passthrough,
       c.granules_written > c.granules_copied AS c2_rewrote_deltas,
       c.dict_cols_remapped > 0 AS c2_remapped_dicts,
       c.rows_out = 25600 AS c2_all_rows
FROM sift._test_f2_compact('ep_events_idx', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts('ep_events_idx', 1, NULL)),
	false, false) c;

SELECT count(*) = 2 AS c2_two_epochs FROM sift._test_f2_parts('ep_events_idx', 1, NULL);
SELECT sift._test_f2_check_keys('ep_events_idx') ~ ' exact$' AS c2_keys_exact;
SELECT count(*) = 0 AS c2_index_clean FROM sift.check('ep_events_idx', true);
SELECT sift_helpers.f2_same('SELECT category, count(*), sum(val) FROM ep_events GROUP BY category ORDER BY category') AS c2_full_dict_parity,
       sift_helpers.f2_same('SELECT count(*), sum(val) FROM ep_events WHERE event_date >= ''2024-09-01'' AND category LIKE ''ep1_fresh_%''') AS c2_ep1_fresh_parity,
       sift_helpers.f2_same('SELECT count(*), sum(val) FROM ep_events WHERE event_date < ''2024-07-01'' AND category LIKE ''ep0_fresh_%''') AS c2_ep0_fresh_parity;

-- 2. C14: Disjoint L1 parts on sift_table joined via sift_part_write_joined keep SEC_TID_HASH.
CREATE FUNCTION hj_tid_hash_stats(bool) RETURNS text LANGUAGE C AS 'pg_sift', 'sift_test_f2_tid_hash_stats';
CREATE TABLE hj_facts (id bigint PRIMARY KEY, entity_id int, event_date date, label text) USING sift_table;
SELECT sift.table_set_option('hj_facts', 'key_order', 'entity_id, event_date') IS NOT NULL AS c14_ko_set;

INSERT INTO hj_facts
SELECT i, 1 + (i - 1) / 100, date '2025-01-01' + (i % 10), 'lbl_shared_' || (i % 8)
FROM generate_series(1, 5000) i;
VACUUM (FREEZE) hj_facts;

INSERT INTO hj_facts
SELECT 10000 + i, 500 + (i - 1) / 100, date '2025-01-01' + (i % 10), 'lbl_shared_' || (i % 8)
FROM generate_series(1, 5000) i;
VACUUM (FREEZE) hj_facts;

SELECT count(*) = 1 AS c14_joined_to_one FROM sift.parts('hj_facts') WHERE kind = 'immutable';
SELECT (SELECT bytes FROM sift.index_size_breakdown('hj_facts') WHERE category = 'tid_index') > 1000 AS c14_has_tid_hash;
SELECT hj_tid_hash_stats(true) IS NOT NULL AS c14_reset_stats;
DELETE FROM hj_facts WHERE id % 250 = 0;
SELECT split_part(hj_tid_hash_stats(false), ' ', 1)::bigint > 0 AS c14_probed_joined_tid_hash;
SELECT count(*) = 9960 AS c14_remaining_rows FROM hj_facts;
SELECT count(*) = 0 AS c14_clean FROM sift.check('hj_facts', true);

-- 3. T3-9 + H6b + T3-10: Lazy pass-through dict remap with unfrozen multi-xact SEC_VERS
--    and JSONB variant exceptions on sift_col, plus range zones on sift_table.
CREATE TABLE hj_mix (
	entity_id bigint,
	event_date date,
	category text,
	payload jsonb,
	val int8
);
INSERT INTO hj_mix
SELECT 1 + (i - 1) / 50,
       date '2025-03-01' + (i % 25),
       'cat_m_' || (i % 12),
       CASE WHEN i % 100 = 0 THEN jsonb_build_object('n', 'not_a_number') ELSE jsonb_build_object('n', i % 50) END,
       i
FROM generate_series(1, 12000) i;
VACUUM (FREEZE) hj_mix;
CREATE INDEX hj_mix_idx ON hj_mix
	USING sift_col (entity_id, event_date, category, payload, val)
	WITH (key_order = 'entity_id, event_date');

-- Two separate non-frozen transactions inserting at tail with new dict entries (forces non-identity
-- dict remap on pass-through granules + multi-xact SEC_VERS on rewritten tail).
INSERT INTO hj_mix
SELECT 238 + (i % 5),
       date '2025-03-26',
       'cat_0_prepend_' || (i % 5),
       jsonb_build_object('n', i),
       50000 + i
FROM generate_series(1, 150) i;
INSERT INTO hj_mix
SELECT 238 + (i % 5),
       date '2025-03-27',
       'cat_0_second_' || (i % 5),
       jsonb_build_object('n', 'bad_tail'),
       60000 + i
FROM generate_series(1, 150) i;
SELECT sift._test_f2_slab_flush('hj_mix_idx', 1, NULL) AS mix_flushed;

SELECT c.done AS mix_hyb_done,
       c.granules_copied > 0 AS mix_used_passthrough,
       c.dict_cols_remapped > 0 AS mix_lazy_remapped,
       c.rows_out = 12300 AS mix_rows_exact
FROM sift._test_f2_compact('hj_mix_idx', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts('hj_mix_idx', 1, NULL)),
	false, false) c;

SELECT sift._test_f2_check_keys('hj_mix_idx') ~ ' exact$' AS mix_keys_exact;
SELECT count(*) = 0 AS mix_clean FROM sift.check('hj_mix_idx', true);
SELECT sift_helpers.f2_same('SELECT category, count(*), sum(val) FROM hj_mix GROUP BY category ORDER BY category') AS mix_cat_parity,
       sift_helpers.f2_same('SELECT count(*) FROM hj_mix WHERE payload->>''n'' = ''bad_tail''') AS mix_exc_parity;

-- 4. T3-10 range zones preserved across hybrid compaction on sift_table.
CREATE TABLE hj_rng (
	entity_id bigint,
	event_date date,
	category text,
	span daterange,
	val int8
) USING sift_table;
SELECT sift.table_set_option('hj_rng', 'key_order', 'entity_id, event_date') IS NOT NULL AS rng_ko_set;
INSERT INTO hj_rng
SELECT 1 + (i - 1) / 50,
       date '2025-03-01' + (i % 25),
       'cat_r_' || (i % 8),
       daterange(date '2025-03-01' + (i % 20), date '2025-03-10' + (i % 20)),
       i
FROM generate_series(1, 12000) i;
VACUUM (FREEZE) hj_rng;
SELECT sift.merge('hj_rng', true) IS NOT NULL AS rng_l2_done;
INSERT INTO hj_rng
SELECT 238 + (i % 5),
       date '2025-03-26',
       'cat_0_rng_' || (i % 4),
       daterange(date '2025-04-01', date '2025-04-05'),
       50000 + i
FROM generate_series(1, 200) i;
VACUUM (FREEZE) hj_rng;
SELECT sift.merge('hj_rng', true) IS NOT NULL AS rng_hyb_done;
SELECT count(*) = 12200 AS rng_count_ok,
       count(*) FILTER (WHERE span && daterange('2025-04-01', '2025-04-10')) = 200 AS rng_rz_ok,
       count(*) FILTER (WHERE category LIKE 'cat_0_rng_%') = 200 AS rng_cat_ok
FROM hj_rng;
SELECT count(*) = 0 AS rng_clean FROM sift.check('hj_rng', true);

DROP TABLE ep_events, hj_facts, hj_mix, hj_rng;
DROP FUNCTION hj_tid_hash_stats(bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
