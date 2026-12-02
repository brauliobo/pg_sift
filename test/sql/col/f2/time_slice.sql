-- Track P3: N-epoch time_slice partitioning for Format Major 2 (sift_col & sift_table):
-- deterministic epoch splitting at build and compaction, (entity_id, event_date) key order inside each
-- epoch part, untouched cold epochs during hot-epoch compaction, time-window pruning, and full parity.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION f2_window(q text, OUT result bigint, OUT parts_read int8, OUT parts_skipped int8) LANGUAGE plpgsql AS $$
DECLARE c int8[];
BEGIN
	SET LOCAL enable_seqscan = off; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = on;
	PERFORM sift._test_f2_prune_counters(true);
	EXECUTE q INTO result;
	c := sift._test_f2_prune_counters(true);
	parts_read := c[1];
	parts_skipped := c[2];
END $$;

CREATE TABLE facts (
	id bigint,
	entity_id int NOT NULL,
	event_date date,
	amount numeric(12, 2),
	score float8
);

-- Option validation rejects invalid specs cleanly
CREATE INDEX facts_bad ON facts USING sift_col (entity_id, event_date, amount, score) WITH (time_slice = '0 days');
CREATE INDEX facts_bad ON facts USING sift_col (entity_id, event_date, amount, score) WITH (time_slice = '1month');
CREATE INDEX facts_bad ON facts USING sift_col (entity_id, event_date, amount, score) WITH (time_slice = 'century');

-- Populate 4 distinct monthly epochs (2024-11, 2024-12, 2025-01, current hot month) + some NULL dates
INSERT INTO facts
SELECT i,
       1 + (i % 50),
       CASE
           WHEN i % 40 = 0 THEN NULL::date
           WHEN i % 4 = 0 THEN date '2024-11-01' + (i % 28)
           WHEN i % 4 = 1 THEN date '2024-12-01' + (i % 28)
           WHEN i % 4 = 2 THEN date '2025-01-01' + (i % 28)
           ELSE date_trunc('month', current_date)::date + (i % 10)
       END,
       (i % 1000) / 10.0,
       (i % 500) / 7.0
FROM generate_series(1, 24000) i;

-- Build with time_slice = '1 month' splits directly into per-epoch BUILT L2 parts
CREATE INDEX facts_idx ON facts
	USING sift_col (entity_id, event_date, amount, score)
	WITH (key_order = 'entity_id, event_date', time_slice = '1 month');

-- Expect 5 epoch-pure L2 BUILT parts (2024-11, 2024-12, 2025-01, hot month, NULLs)
SELECT count(*) = 5 AS five_epoch_parts,
       bool_and(level = 2) AS all_l2,
       bool_and((flags & 16) = 16) AS all_built,
       count(*) FILTER (WHERE (flags & 32) <> 0) = 1 AS one_hot_epoch,
       count(*) FILTER (WHERE (flags & 64) <> 0) = 4 AS four_cold_epochs
FROM sift._test_f2_parts('facts_idx', 1, NULL);

SELECT sift._test_f2_check_keys('facts_idx') ~ ' exact$' AS build_keys_exact;
SELECT count(*) = 0 AS build_clean FROM sift.check('facts_idx', true);

-- Time-range pruning opens only the matching epoch part (1 read, 4 skipped)
SELECT result > 0 AS got_rows, parts_read = 1 AS opened_one_epoch, parts_skipped = 4 AS skipped_four_epochs
FROM f2_window('SELECT count(*) FROM facts WHERE event_date >= ''2024-12-01'' AND event_date < ''2025-01-01''');

-- Snapshot historical cold epoch part generations (2024-11, 2024-12, 2025-01, NULLs)
CREATE TEMP TABLE cold_snapshot AS
SELECT part_gen, nrows
FROM sift._test_f2_parts('facts_idx', 1, NULL)
WHERE (flags & 64) <> 0
ORDER BY part_gen;

-- Insert 4 new hot-month batches touching existing entities 1..50 + delete hot rows, then VACUUM
DO $$
BEGIN
	FOR b IN 1 .. 4 LOOP
		INSERT INTO facts
		SELECT 100000 + b * 10000 + i,
		       1 + (i % 50),
		       date_trunc('month', current_date)::date + (i % 10),
		       i / 10.0,
		       i / 3.0
		FROM generate_series(1, 2500) i;
		COMMIT;
	END LOOP;
END $$;
DELETE FROM facts WHERE id > 100000 AND id % 100 = 0;
VACUUM (FREEZE) facts;

-- Cold epoch parts MUST remain untouched (exact same part_gen set -> zero write amp on cold epochs!)
SELECT (SELECT array_agg(part_gen ORDER BY part_gen) FROM sift._test_f2_parts('facts_idx', 1, NULL) WHERE (flags & 64) <> 0)
         = (SELECT array_agg(part_gen ORDER BY part_gen) FROM cold_snapshot) AS cold_epochs_untouched,
       count(*) FILTER (WHERE (flags & 32) <> 0) <= 2 AS hot_epoch_consolidated,
       bool_and((flags & 16) = 16) AS all_built_preserved
FROM sift._test_f2_parts('facts_idx', 1, NULL);

DROP TABLE cold_snapshot;

-- Query parity across epochs: time window, lead-key equality, ordered scan, and NULL epoch
SELECT sift_helpers.f2_same('SELECT count(*), round(sum(amount), 2), round(sum(score)::numeric, 2) FROM facts WHERE event_date >= ''2024-12-01'' AND event_date < ''2025-01-01''') AS dec_month_parity;
SELECT sift_helpers.f2_same('SELECT count(*), round(sum(amount), 2) FROM facts WHERE entity_id = 17') AS lead_key_across_epochs;
SELECT sift_helpers.f2_same('SELECT id, event_date FROM facts WHERE entity_id = 17 AND event_date IS NOT NULL ORDER BY event_date, id LIMIT 20') AS ordered_lead_key;
SELECT sift_helpers.f2_same('SELECT count(*), round(sum(amount), 2) FROM facts WHERE event_date IS NULL') AS null_epoch_parity;
SELECT sift._test_f2_check_keys('facts_idx') ~ ' exact$' AS post_compact_keys_exact;
SELECT count(*) = 0 AS post_compact_clean FROM sift.check('facts_idx', true);

-- Test ALTER INDEX SET (time_slice = '1 month') splitting pre-existing straddler parts
CREATE TABLE unsplit_facts (id bigint, entity_id int, event_date date, amount numeric(10, 2));
INSERT INTO unsplit_facts
SELECT i, 1 + (i % 20), date '2024-07-01' + ((i % 90)), i / 4.0
FROM generate_series(1, 12000) i;
CREATE INDEX unsplit_idx ON unsplit_facts USING sift_col (entity_id, event_date, amount) WITH (key_order = 'entity_id, event_date');
SELECT count(*) = 1 AS single_straddler_before FROM sift.parts('unsplit_idx') WHERE kind = 'immutable';
ALTER INDEX unsplit_idx SET (time_slice = '1 month');
VACUUM unsplit_facts;
SELECT count(*) = 3 AS split_into_three_months,
       bool_and((flags & 16) = 16) AS split_built_preserved
FROM sift._test_f2_parts('unsplit_idx', 1, NULL);
SELECT parts_read = 1 AS altered_opened_one_epoch, parts_skipped = 2 AS altered_pruned_two_epochs
FROM f2_window('SELECT count(*) FROM unsplit_facts WHERE event_date >= ''2024-08-01'' AND event_date < ''2024-09-01''');
SELECT sift._test_f2_check_keys('unsplit_idx') ~ ' exact$' AS altered_keys_exact;
SELECT sift_helpers.f2_same('SELECT date_trunc(''month'', event_date), count(*), sum(amount) FROM unsplit_facts GROUP BY 1 ORDER BY 1') AS altered_parity;
SELECT count(*) = 0 AS altered_clean FROM sift.check('unsplit_idx', true);

-- Test sift_table time_slice option (valid/invalid + multi-epoch split + pruning + query parity)
CREATE TABLE tbl_facts (id bigint, entity_id int, event_date date, amount numeric(10, 2), score float8) USING sift_table;
SELECT sift.table_set_option('tbl_facts', 'key_order', 'entity_id, event_date') IS NOT NULL AS ko_set;
SELECT sift.table_set_option('tbl_facts', 'time_slice', 'bogus');
SELECT sift.table_set_option('tbl_facts', 'time_slice', '1 month') IS NOT NULL AS ts_set;
SELECT sift.table_get_option('tbl_facts', 'time_slice') AS ts_opt;

INSERT INTO tbl_facts
SELECT i, 1 + (i % 25), date '2025-01-01' + (i % 85), i / 2.0, (i % 300) / 5.0
FROM generate_series(1, 16000) i;
VACUUM (FREEZE) tbl_facts;

SELECT count(*) = 3 AS tbl_three_months,
       bool_and((flags & 16) = 16) AS tbl_built_preserved
FROM sift._test_f2_parts('tbl_facts', 1, NULL);

SELECT sift_helpers.f2_same('SELECT entity_id, count(*), sum(amount) FROM tbl_facts WHERE event_date >= ''2025-02-01'' AND event_date < ''2025-03-01'' GROUP BY entity_id ORDER BY entity_id') AS tbl_month_parity;
SELECT sift_helpers.f2_same('SELECT count(*), round(sum(score)::numeric, 2) FROM tbl_facts WHERE entity_id = 12') AS tbl_lead_parity;
SELECT count(*) = 0 AS tbl_clean FROM sift.check('tbl_facts', true);

-- Hybrid zero-decode compaction across multi-epoch L2 parts + selective hot delta
CREATE TABLE hyb_facts (id bigint, entity_id int, event_date date, cat text, amount int8);
INSERT INTO hyb_facts
SELECT i, 1 + (i - 1) / 80, CASE WHEN i % 2 = 0 THEN date '2024-06-01' ELSE date '2024-09-01' END + (i % 15), 'c' || (i % 4), i
FROM generate_series(1, 36000) i;
CREATE INDEX hyb_idx ON hyb_facts USING sift_col (entity_id, event_date, cat, amount)
	WITH (key_order = 'entity_id, event_date', time_slice = '1 month');
INSERT INTO hyb_facts
SELECT 50000 + i, 440 + (i % 10), date '2024-09-20' + (i % 5), 'c0', i
FROM generate_series(1, 200) i;
VACUUM (FREEZE) hyb_facts;
SELECT c.done, c.granules_copied > 0 AS hyb_used_passthrough, c.rows_out = 36200 AS hyb_all_rows
FROM sift._test_f2_compact('hyb_idx', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts('hyb_idx', 1, NULL)), false, false) c;
SELECT count(*) = 2 AS hyb_two_epochs_kept, bool_and((flags & 16) = 16) AS hyb_built_preserved
FROM sift._test_f2_parts('hyb_idx', 1, NULL);
SELECT sift._test_f2_check_keys('hyb_idx') ~ ' exact$' AS hyb_keys_exact;
SELECT sift_helpers.f2_same('SELECT date_trunc(''month'', event_date), count(*), sum(amount) FROM hyb_facts GROUP BY 1 ORDER BY 1') AS hyb_parity;
SELECT count(*) = 0 AS hyb_clean FROM sift.check('hyb_idx', true);

DROP TABLE facts, unsplit_facts, tbl_facts, hyb_facts;
DROP FUNCTION f2_window(text);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
