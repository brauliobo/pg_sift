-- Format 2.0 maintenance regression suite (Track F3):
-- T-P0-10: Hybrid compaction bucketed SEC_PREAGG (bin_meas != 0) & same_preagg_cubes rejection
-- T-P0-11: Hybrid compaction FSST/ZSTD codec dict retention with pass-through granules
-- T-P0-12: Hybrid compaction truncated key marks clear SIFT_KEY_MARKS_EXACT
-- T-P0-13: Online track_seal full probe (L0 slab, L0 part, non-BUILT L1, VM all-visible) & witness-bound TRACK_PROBED
-- T-P0-14: lockfree_attempt dv_gen allocation on DV delta append fallback
-- T-P1-7:  SEC_POINT rebuilt and SEC_ROW_PACK preserved through hybrid compaction
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION f3_answer(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO r;
	RETURN r;
EXCEPTION WHEN OTHERS THEN
	RETURN 'error ' || SQLSTATE || ' ' || SQLERRM;
END $$;

CREATE FUNCTION f3_preagg_same(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text; l text; n int := 0;
BEGIN
	SET LOCAL seq_page_cost = 10000;
	SET LOCAL random_page_cost = 10000;
	SET LOCAL sift.enable_agg = on;
	a := f3_answer(q);
	BEGIN
		FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) ' || q LOOP
			n := n + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0);
		END LOOP;
	EXCEPTION WHEN OTHERS THEN
		n := -1;
	END;
	SET LOCAL sift.enable_agg = off;
	b := f3_answer(q);
	RETURN (CASE WHEN a IS DISTINCT FROM b THEN 'DIFFERENT' ELSE 'same' END)
		|| ' ' || (CASE WHEN n > 0 THEN 'preagg' WHEN n < 0 THEN 'err' ELSE 'scan' END)
		|| ' ' || (CASE WHEN a LIKE 'error %' THEN a ELSE 'ok' END);
END $$;

CREATE FUNCTION f3_point_keys(index regclass) RETURNS text LANGUAGE C AS 'pg_sift', 'sift_test_f2_point_keys';
CREATE FUNCTION f3_row_pack_parts(rel regclass) RETURNS text LANGUAGE C AS 'pg_sift', 'sift_test_f2_row_pack_parts';
CREATE FUNCTION f3_row_pack_policy(int) RETURNS int LANGUAGE C AS 'pg_sift', 'sift_test_f2_row_pack_policy';

-- ============================================================================
-- T-P0-10a: Hybrid compaction with bucketed SEC_PREAGG (bin_meas != 0) + COUNT(DISTINCT)
-- ============================================================================
SET sift.test_limits = 'f2_granule_rows=2048';

CREATE TABLE m10 (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	group_id int NOT NULL,
	code text NOT NULL,
	metrics jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO m10
SELECT i,
       (i % 25) + 1,
       (i % 19) + 1,
       (ARRAY['alpha', 'beta', 'gamma', 'delta', 'epsilon', 'zeta', 'eta', 'theta', 'iota', 'kappa', 'lambda', 'mu', 'nu', 'xi', 'omicron', 'pi', 'rho'])[1 + (i % 17)],
       CASE i % 13
           WHEN 0 THEN NULL
           WHEN 1 THEN '{}'
           WHEN 2 THEN '{"score": null, "lat": 6.0}'
           WHEN 3 THEN '{"score": 6.0, "lat": 8.0}'
           WHEN 4 THEN '{"score": 8.0, "lat": 5.0}'
           ELSE jsonb_build_object('score', (i % 21) * 0.5, 'lat', (i % 15) * 0.75)
       END
FROM generate_series(1, 14000) i;

CREATE INDEX m10_idx ON m10 USING sift_col (id, entity_id, group_id, code, metrics)
	WITH (key_order = 'id', paths = 'metrics.* float8', buckets = 'metrics.*: [6.0, 8.0]');
VACUUM (FREEZE) m10;

-- Promote to L2 BUILT so dominant input is L2
SELECT done AS m10_l2_done
FROM sift._test_f2_compact('m10_idx', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts('m10_idx', 1, NULL)), false, false);

-- Insert tail delta with new dictionary words (triggers code STR dict remap!) + delete inside one middle granule
INSERT INTO m10
SELECT 20000 + i,
       (i % 25) + 1,
       (i % 19) + 1,
       (ARRAY['sigma', 'tau', 'upsilon', 'phi', 'chi'])[1 + (i % 5)],
       jsonb_build_object('score', (i % 21) * 0.5, 'lat', (i % 15) * 0.75)
FROM generate_series(1, 512) i;
SELECT sift.promote('m10_idx') >= 0 AS m10_promoted_tail;
DELETE FROM m10 WHERE id BETWEEN 5000 AND 5099;
VACUUM (FREEZE) m10;

SELECT c.done AS m10_hyb_done,
       c.granules_copied > 0 AS m10_used_passthrough,
       c.granules_written > c.granules_copied AS m10_rewrote_dirty,
       c.dict_cols_remapped > 0 AS m10_remapped_dicts,
       c.rows_out = (SELECT count(*) FROM m10) AS m10_rows_exact
FROM sift._test_f2_compact('m10_idx', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts('m10_idx', 1, NULL)), false, false) c;

SELECT count(*) = 0 AS m10_check_clean FROM sift.check('m10_idx', true);
ANALYZE m10;

SELECT q, f3_preagg_same(q) AS res FROM unnest(ARRAY[
	'SELECT m.key, count(DISTINCT group_id) FILTER (WHERE m.value::float8 >= 8.0), count(DISTINCT group_id) FILTER (WHERE m.value::float8 <= 6.0) FROM m10, jsonb_each_text(m10.metrics) m GROUP BY 1',
	'SELECT m.key, count(DISTINCT group_id) FILTER (WHERE m.value::float8 > 6.0 AND m.value::float8 < 8.0), count(DISTINCT code) FILTER (WHERE m.value::float8 >= 8.0) FROM m10, jsonb_each_text(m10.metrics) m GROUP BY 1',
	'SELECT m.key, count(DISTINCT code) FILTER (WHERE m.value::float8 >= 8.0), count(DISTINCT code) FILTER (WHERE m.value::float8 < 6.0), count(*), sum(m.value::float8) FROM m10, jsonb_each_text(m10.metrics) m GROUP BY 1'
]) q;

-- ============================================================================
-- T-P0-10b: Mismatched bin_meas / bin_cut rejected by same_preagg_cubes
-- ============================================================================
SET sift.test_limits = 'f2_granule_rows=512';
CREATE TABLE m10b (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	metrics jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO m10b
SELECT i, 1 + (i - 1) / 64, jsonb_build_object('score', (i % 21) * 0.5, 'lat', (i % 15) * 0.75)
FROM generate_series(1, 3072) i;

CREATE INDEX m10b_idx ON m10b USING sift_col (entity_id, id, metrics)
	WITH (key_order = 'entity_id, id', paths = 'metrics.* float8', preagg = 'rollup(metrics.*)', buckets = 'metrics.*: [6.0, 8.0]');
VACUUM (FREEZE) m10b;

SELECT done AS m10b_l2_done
FROM sift._test_f2_compact('m10b_idx', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts('m10b_idx', 1, NULL)), false, false);

-- Change buckets to [4.0, 7.0] and insert disjoint keys -> second part has different bin_cut
ALTER INDEX m10b_idx SET (buckets = 'metrics.*: [4.0, 7.0]');
INSERT INTO m10b
SELECT 10000 + i, 200 + (i - 1) / 64, jsonb_build_object('score', (i % 21) * 0.5, 'lat', (i % 15) * 0.75)
FROM generate_series(1, 1536) i;
VACUUM (FREEZE) m10b;

-- Reset buckets -> third disjoint part has bin_meas = 0 (different cell size!)
ALTER INDEX m10b_idx RESET (buckets);
INSERT INTO m10b
SELECT 20000 + i, 400 + (i - 1) / 64, jsonb_build_object('score', (i % 21) * 0.5, 'lat', (i % 15) * 0.75)
FROM generate_series(1, 1536) i;
VACUUM (FREEZE) m10b;

-- Compact all three together: dominant passes through, mismatched-cube parts must be rewritten
SELECT c.done AS m10b_hyb_done,
       c.rows_out = (SELECT count(*) FROM m10b) AS m10b_rows_exact
FROM sift._test_f2_compact('m10b_idx', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts('m10b_idx', 1, NULL)), false, false) c;

SELECT count(*) = 0 AS m10b_check_clean FROM sift.check('m10b_idx', true);
ANALYZE m10b;
SELECT f3_preagg_same('SELECT m.key, count(*), count(*) FILTER (WHERE m.value::float8 >= 8.0), count(*) FILTER (WHERE m.value::float8 <= 6.0), sum(m.value::float8) FROM m10b, jsonb_each_text(m10b.metrics) m GROUP BY 1') AS m10b_parity;

DROP TABLE m10, m10b;

-- ============================================================================
-- T-P0-11: Hybrid compaction FSST/ZSTD codec dict retention
-- ============================================================================
RESET sift.test_limits;
CREATE TABLE m11 (
	id int PRIMARY KEY,
	cat text NOT NULL,
	fsst_col text NOT NULL,
	zstd_col text NOT NULL
) WITH (autovacuum_enabled = false);

-- Dominant L2 part: low-card cat (STR dict) + high-card <64B fsst_col + high-card long zstd_col (ZSTD dict)
INSERT INTO m11
SELECT i,
       (ARRAY['alpha', 'beta', 'gamma', 'delta', 'epsilon'])[1 + i % 5],
       'https://example.com/' || substr(md5((i * 7)::text), 1, 10) || '/item' || (i % 5000),
       (SELECT string_agg(substr(md5('w' || ((i * 31 + j * 17 + (i * j) % 13 + (i * j * j) % 7) % 3000)), 1, 8), ' ')
        FROM generate_series(1, 30) j)
FROM generate_series(1, 24000) i;

CREATE INDEX m11_idx ON m11 USING sift_col (id, cat, fsst_col, zstd_col) WITH (key_order = 'id');
-- Force L2 rewrite so ZSTD codec dict trains on zstd_col while cat has STR dict
DELETE FROM m11 WHERE id % 4 = 0;
VACUUM (FREEZE) m11;
SELECT done AS m11_l2_done
FROM sift._test_f2_compact('m11_idx', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts('m11_idx', 1, NULL)), false, false);

SELECT bytes >= 10000 AS m11_dom_has_zstd_dict
FROM sift.index_size_breakdown('m11_idx') WHERE category = 'dicts';

-- Small disjoint L1 part with pure-word low-cardinality fsst_col & zstd_col (gets part STR dicts on both!)
SET sift.test_limits = 'f2_granule_rows=512,l0_slab_flush_rows=512';
INSERT INTO m11
SELECT 30000 + i,
       'zeta',
       (ARRAY['north', 'south', 'east'])[1 + i % 3],
       (ARRAY['amber', 'cobalt', 'jade'])[1 + i % 3]
FROM generate_series(1, 1200) i;
SELECT sift.promote('m11_idx') >= 0 AS m11_promoted_l1;
VACUUM (FREEZE) m11;

SELECT c.done AS m11_hyb_done,
       c.granules_copied > 0 AS m11_used_passthrough,
       c.rows_out = (SELECT count(*) FROM m11) AS m11_rows_exact
FROM sift._test_f2_compact('m11_idx', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts('m11_idx', 1, NULL)), false, false) c;

SELECT bytes >= 10000 AS m11_kept_zstd_dict
FROM sift.index_size_breakdown('m11_idx') WHERE category = 'dicts';
SELECT count(*) = 0 AS m11_check_clean FROM sift.check('m11_idx', true);
-- Index-only/agg reads directly decode pass-through granules' zstd_col & fsst_col
SELECT sift_helpers.f2_same('SELECT count(*), sum(length(fsst_col)), sum(length(zstd_col)) FROM m11') AS m11_full_agg_parity,
       sift_helpers.f2_same('SELECT count(*) FROM m11 WHERE fsst_col LIKE ''https://example.com/a%''') AS m11_fsst_like_parity,
       sift_helpers.f2_same('SELECT count(*) FROM m11 WHERE zstd_col LIKE ''%a%''') AS m11_zstd_like_parity,
       sift_helpers.f2_same('SELECT count(*) FROM m11 WHERE fsst_col = ''north''') AS m11_short_parity;

DROP TABLE m11;

-- ============================================================================
-- T-P0-12: Hybrid compaction truncated key marks clear SIFT_KEY_MARKS_EXACT
-- ============================================================================
SET sift.test_limits = 'f2_granule_rows=512';
CREATE TABLE m12 (
	k text COLLATE "C" NOT NULL,
	id int NOT NULL,
	v int NOT NULL
) WITH (autovacuum_enabled = false);

-- Dominant L2 part has short keys -> SIFT_KEY_MARKS_EXACT starts true.
-- Granule 1 starts at ('00_000002', 513) and also holds ('00_000003', 1..511), so id's zone map [1, 513]
-- cannot prune id < 513; only SEC_KEY_MARKS's above_range(exact) prunes Granule 1.
INSERT INTO m12 SELECT '00_000001', i, i FROM generate_series(1, 512) i;
INSERT INTO m12 SELECT '00_000002', 513, 1;
INSERT INTO m12 SELECT '00_000003', i, i FROM generate_series(1, 511) i;
INSERT INTO m12 SELECT '00_000004', i, i FROM generate_series(1, 1024) i;

CREATE INDEX m12_idx ON m12 USING sift_col (k, id, v) WITH (key_order = 'k, id');
VACUUM (FREEZE) m12;

SELECT done AS m12_l2_done
FROM sift._test_f2_compact('m12_idx', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts('m12_idx', 1, NULL)), false, false);

-- Before long keys: SIFT_KEY_MARKS_EXACT=true -> above_range prunes Granule 1 (read=0)
SET sift.agg_force = on;
SELECT sift._test_f2_scan_counters(true) IS NOT NULL AS m12_reset_before;
SELECT count(*) = 0 AS m12_before_zero FROM m12 WHERE k = '00_000002' AND id < 513;
SELECT (sift._test_f2_scan_counters(true))[4] = 0 AS m12_marks_exact_before;
RESET sift.agg_force;

-- Tail part with long shared-prefix keys (> 40 bytes -> cut = true)
INSERT INTO m12
SELECT repeat('a', 50) || lpad(i::text, 4, '0'), 3000 + i, i
FROM generate_series(1, 512) i;
VACUUM (FREEZE) m12;

SELECT c.done AS m12_hyb_done,
       c.granules_copied > 0 AS m12_used_passthrough,
       c.granules_written > c.granules_copied AS m12_rewrote_tail
FROM sift._test_f2_compact('m12_idx', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts('m12_idx', 1, NULL)), false, false) c;

SELECT count(*) = 0 AS m12_check_clean FROM sift.check('m12_idx', true);

-- After hybrid compaction with truncated rewritten keys: SIFT_KEY_MARKS_EXACT=false -> above_range keeps Granule 1 (read=1)
SET sift.agg_force = on;
SELECT sift._test_f2_scan_counters(true) IS NOT NULL AS m12_reset_after;
SELECT count(*) = 0 AS m12_after_zero FROM m12 WHERE k = '00_000002' AND id < 513;
SELECT (sift._test_f2_scan_counters(true))[4] = 1 AS m12_marks_exact_cleared;
RESET sift.agg_force;

SELECT sift_helpers.f2_same('SELECT id FROM m12 WHERE k < repeat(''a'', 50) || ''0250''', false) AS m12_lt_parity,
       sift_helpers.f2_same('SELECT id FROM m12 WHERE k <= repeat(''a'', 50) || ''0250''', false) AS m12_le_parity,
       sift_helpers.f2_same('SELECT id FROM m12 WHERE k = repeat(''a'', 50) || ''0250''', false) AS m12_eq_parity,
       sift_helpers.f2_same('SELECT id FROM m12 WHERE k = ''00_000002'' AND id <= 513', false) AS m12_comp_parity;

DROP TABLE m12;

-- ============================================================================
-- T-P0-13: Online track_seal full probe (L0 slab, L0 part, non-BUILT L1, VM all-visible)
--          + witness-bound TRACK_PROBED across trigger disable/re-enable
-- ============================================================================
CREATE TABLE m13 (
	id int PRIMARY KEY,
	k int NOT NULL,
	val int NOT NULL
) WITH (autovacuum_enabled = false);

-- 1. Build initial BUILT part with track_changes = off and VM all-visible heap pages
INSERT INTO m13 SELECT i, i % 64, i FROM generate_series(1, 2048) i;
VACUUM (FREEZE) m13;
CREATE INDEX m13_idx ON m13 USING sift_col (k, id, val)
	WITH (key_order = 'k, id', track_changes = 'off');

-- Delete from VM all-visible heap pages and run VACUUM (INDEX_CLEANUP OFF) so pages stay VM all-visible
DELETE FROM m13 WHERE id BETWEEN 1 AND 200;
VACUUM (INDEX_CLEANUP OFF) m13;

-- 2. Insert L0 part (via promote), non-BUILT L1 part (direct L1 >= 1024 rows), and L0 slab (40 rows)
SET sift.test_limits = 'f2_granule_rows=512,l0_slab_flush_rows=512';
INSERT INTO m13 SELECT 3000 + i, i % 64, 3000 + i FROM generate_series(1, 300) i;
SELECT sift.promote('m13_idx') >= 0 AS m13_promoted_l0;
INSERT INTO m13 SELECT 4000 + i, i % 64, 4000 + i FROM generate_series(1, 2100) i;
INSERT INTO m13 SELECT 7000 + i, i % 64, 7000 + i FROM generate_series(1, 40) i;

-- Verify all 4 layers exist before deletes: L0 slab (dirty_rows > 0), L0 part, non-BUILT L1 part, BUILT part
SELECT count(*) FILTER (WHERE level = 0) >= 1 AS m13_has_l0_part,
       count(*) FILTER (WHERE level = 1 AND (flags & 16) = 0) >= 1 AS m13_has_nonbuilt_l1,
       count(*) FILTER (WHERE (flags & 16) = 16) >= 1 AS m13_has_built
FROM sift._test_f2_parts('m13_idx', 1, NULL);

-- Delete across L0 part, non-BUILT L1 part, and L0 slab while track_changes = off
DELETE FROM m13 WHERE id BETWEEN 3001 AND 3100;
DELETE FROM m13 WHERE id BETWEEN 4001 AND 4200;
DELETE FROM m13 WHERE id BETWEEN 7001 AND 7020;

-- Enable track_changes and seal online via SIFT_MK_TRACK_SEAL
ALTER INDEX m13_idx SET (track_changes = 'ctid');
SET sift.async_maintenance = on;
SELECT sift._test_maint_enqueue('m13_idx', 9) IS NOT NULL AS m13_enq1;

DO $$
DECLARE
	deadline timestamptz := clock_timestamp() + interval '15 seconds';
	settled bool := false;
BEGIN
	WHILE clock_timestamp() < deadline LOOP
		SELECT t.triggers AND t.complete AND t.heap_free INTO settled
		FROM sift.col_tracking('m13_idx') t;
		EXIT WHEN settled;
		PERFORM pg_sleep(0.05);
	END LOOP;
	IF NOT settled THEN
		RAISE EXCEPTION 'T-P0-13a: m13_idx did not seal online';
	END IF;
END $$;

SELECT sift_helpers.f2_same('SELECT count(*), sum(val) FROM m13 WHERE k >= 0') AS m13a_zero_ghosts;

-- T-P0-13b: Trigger disable -> unheard DELETE -> trigger re-enable (new witness, stale TRACK_PROBED!)
DO $$
DECLARE tg text;
BEGIN
	SELECT tgname INTO tg
	FROM pg_trigger
	WHERE tgrelid = 'm13'::regclass AND tgfoid = 'sift.col_track_old_rows'::regproc
	LIMIT 1;
	EXECUTE format('ALTER TABLE m13 DISABLE TRIGGER %I', tg);
END $$;

DELETE FROM m13 WHERE id BETWEEN 500 AND 599;

DO $$
DECLARE tg text;
BEGIN
	SELECT tgname INTO tg
	FROM pg_trigger
	WHERE tgrelid = 'm13'::regclass AND tgfoid = 'sift.col_track_old_rows'::regproc
	LIMIT 1;
	EXECUTE format('ALTER TABLE m13 ENABLE ALWAYS TRIGGER %I', tg);
END $$;

SELECT sift._test_maint_enqueue('m13_idx', 9) IS NOT NULL AS m13_enq2;

DO $$
DECLARE
	deadline timestamptz := clock_timestamp() + interval '15 seconds';
	settled bool := false;
BEGIN
	WHILE clock_timestamp() < deadline LOOP
		SELECT t.triggers AND t.complete AND t.heap_free INTO settled
		FROM sift.col_tracking('m13_idx') t;
		EXIT WHEN settled;
		PERFORM pg_sleep(0.05);
	END LOOP;
	IF NOT settled THEN
		RAISE EXCEPTION 'T-P0-13b: m13_idx did not re-seal online after trigger re-enable';
	END IF;
END $$;

SELECT sift_helpers.f2_same('SELECT count(*), sum(val) FROM m13 WHERE k >= 0') AS m13b_reprobe_zero_ghosts;

-- Also verify off -> DELETE -> on -> seal cycle
ALTER INDEX m13_idx SET (track_changes = 'off');
DELETE FROM m13 WHERE id BETWEEN 600 AND 699;
ALTER INDEX m13_idx SET (track_changes = 'ctid');
SELECT sift._test_maint_enqueue('m13_idx', 9) IS NOT NULL AS m13_enq3;

DO $$
DECLARE
	deadline timestamptz := clock_timestamp() + interval '15 seconds';
	settled bool := false;
BEGIN
	WHILE clock_timestamp() < deadline LOOP
		SELECT t.triggers AND t.complete AND t.heap_free INTO settled
		FROM sift.col_tracking('m13_idx') t;
		EXIT WHEN settled;
		PERFORM pg_sleep(0.05);
	END LOOP;
	IF NOT settled THEN
		RAISE EXCEPTION 'T-P0-13c: m13_idx did not re-seal after off/on cycle';
	END IF;
END $$;

SELECT sift_helpers.f2_same('SELECT count(*), sum(val) FROM m13 WHERE k >= 0') AS m13c_toggle_zero_ghosts;
SET sift.async_maintenance = off;

DROP TABLE m13;

-- ============================================================================
-- T-P0-14: lockfree_attempt dv_gen allocation when part 0 DV append falls back
-- ============================================================================
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE m14 (
	id int PRIMARY KEY,
	k int NOT NULL
) WITH (autovacuum_enabled = false);

-- Part A (512 granules = 32,768 rows) -> 1-page base DV (~4.6 KB)
INSERT INTO m14 SELECT i, i FROM generate_series(1, 32768) i;
CREATE INDEX m14_idx ON m14 USING sift_col (k, id)
	WITH (key_order = 'k', track_changes = 'ctid');

-- Part B (128 rows in a second part with NO DV yet, same partition 1)
INSERT INTO m14 SELECT 40000 + i, 40000 + i FROM generate_series(1, 128) i;
SELECT sift.promote('m14_idx') >= 0 AS m14_promoted_part_b;
SELECT max(part_gen) AS m14_gen_b FROM sift._test_f2_parts('m14_idx', 1, NULL) \gset
SELECT count(*) = 2 AS m14_two_parts FROM sift._test_f2_parts('m14_idx', 1, NULL);

-- Create initial 1-page DV (~4.6 KB) on Part A (1 dead row in each of 512 granules)
DELETE FROM m14 WHERE id <= 32768 AND (id - 1) % 64 = 0;

-- A DELETE resolves under the partition lock its flush holds, so lockfree_attempt runs only for a bulk delete without it: VACUUM's.
-- Without track_changes the next delete reaches the index through VACUUM, while Part A keeps the unsettled DV above.
ALTER INDEX m14_idx SET (track_changes = 'off');

-- Single lock-free bulk delete hitting Part A (1536 <= 2048 marks -> can_append=true, 10.2 KB > 1 page -> FALLBACK!)
-- AND Part B (no DV -> can_append=false, allocates only nparts - 1 = 1 gen in first loop!)
DELETE FROM m14 WHERE (id <= 32768 AND (id - 1) % 64 BETWEEN 1 AND 3) OR id = 40001;
VACUUM m14;

-- Verify Part A fell back to full DV rewrite immediately inside lockfree_attempt (ndead updated to 2048)
SELECT bool_and(CASE WHEN level = 2 THEN ndead = 2048 ELSE ndead = 1 END) AS m14_fallback_rewrote_dv
FROM sift._test_f2_parts('m14_idx', 1, NULL);

-- Promote Part C: with gen_end tracking fixed, lockfree_attempt allocated fresh gens on fallback so part_c_gen >= gen_b + 11
INSERT INTO m14 SELECT 50000 + i, 50000 + i FROM generate_series(1, 100) i;
SELECT sift.promote('m14_idx') >= 0 AS m14_promoted_part_c;
SELECT max(part_gen) - :m14_gen_b >= 11 AS m14_allocated_fallback_gens
FROM sift._test_f2_parts('m14_idx', 1, NULL);

-- Subsequent delete must never collide on dv_gen / part_gen
DELETE FROM m14 WHERE id BETWEEN 40002 AND 40070;
VACUUM m14;
SELECT count(*) = 0 AS m14_check_clean FROM sift.check('m14_idx', true);
SELECT sift_helpers.f2_same('SELECT count(*), sum(k) FROM m14') AS m14_parity;

DROP TABLE m14;

-- ============================================================================
-- T-P1-7: SEC_POINT rebuilt and SEC_ROW_PACK preserved through hybrid compaction
-- ============================================================================
SET sift.test_limits = 'f2_granule_rows=2048';

-- P1-7a: SEC_POINT on sift_col survives hybrid compaction
CREATE TABLE m17a (
	entity_id bigint NOT NULL,
	ext_id bigint NOT NULL,
	label text NOT NULL,
	f1 float8, f2 float8, f3 float8, f4 float8, f5 float8, f6 float8
) WITH (autovacuum_enabled = false);

INSERT INTO m17a
SELECT 1 + (i - 1) / 64,
       (i * 7919) % 1000003,
       'lbl_' || (i % 10) || '_' || repeat('x', 40),
       sin(i * 0.1), sin(i * 0.2), sin(i * 0.3), sin(i * 0.4), sin(i * 0.5), sin(i * 0.6)
FROM generate_series(1, 20000) i;

CREATE INDEX m17a_idx ON m17a USING sift_col (entity_id, ext_id, label, f1, f2, f3, f4, f5, f6)
	WITH (key_order = 'entity_id');
VACUUM (FREEZE) m17a;

SELECT done AS m17a_l2_done
FROM sift._test_f2_compact('m17a_idx', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts('m17a_idx', 1, NULL)), false, false);
SELECT f3_point_keys('m17a_idx') LIKE '%1:ext_id:1:%' AS m17a_has_point_before;

-- Overlapping tail + delete -> hybrid compaction
INSERT INTO m17a
SELECT 305 + (i % 10),
       2000000 + i,
       'lbl_new_' || repeat('y', 40),
       0.1, 0.2, 0.3, 0.4, 0.5, 0.6
FROM generate_series(1, 200) i;
DELETE FROM m17a WHERE entity_id = 150;
VACUUM (FREEZE) m17a;

SELECT c.done AS m17a_hyb_done,
       c.granules_copied > 0 AS m17a_used_passthrough,
       c.granules_written > c.granules_copied AS m17a_rewrote_dirty
FROM sift._test_f2_compact('m17a_idx', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts('m17a_idx', 1, NULL)), false, false) c;

SELECT f3_point_keys('m17a_idx') LIKE '%1:ext_id:1:20136%' AS m17a_has_point_after;
SELECT count(*) = 0 AS m17a_check_clean FROM sift.check('m17a_idx', true);
SELECT sift_helpers.f2_same('SELECT entity_id, ext_id FROM m17a WHERE ext_id IN (7919, 2000050)', false) AS m17a_point_parity;

-- P1-7b: SEC_ROW_PACK on indexed sift_table is not stripped by hybrid compaction
SELECT f3_row_pack_policy(100000) = 40 AS m17b_policy_set;
CREATE TABLE m17b (
	id bigint PRIMARY KEY,
	entity_id int NOT NULL,
	val int NOT NULL,
	label text NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('m17b', 'key_order', 'entity_id, id') IS NOT NULL AS m17b_key_set;

INSERT INTO m17b
SELECT i, 1 + (i - 1) / 64, i, 'row_' || (i % 20)
FROM generate_series(1, 20000) i;
VACUUM (FREEZE) m17b;

SELECT split_part(trim(f3_row_pack_parts('m17b')), ' ', 6)::bigint > 0
       AND (split_part(trim(f3_row_pack_parts('m17b')), ' ', 2)::int & 128) <> 0 AS m17b_has_rpack_before;

-- Overlapping L1 batch + >= 10% dead triggers compaction of L2 + L1
INSERT INTO m17b
SELECT 30000 + i, 305 + (i % 10), 30000 + i, 'row_new'
FROM generate_series(1, 1500) i;
DELETE FROM m17b WHERE entity_id BETWEEN 140 AND 180;
VACUUM (FREEZE) m17b;
SELECT sift.table_maintain('m17b') IS NOT NULL AS m17b_maintained;

SELECT bool_and(split_part(line, ' ', 6)::bigint > 0 AND (split_part(line, ' ', 2)::int & 128) <> 0) AS m17b_has_rpack_after
FROM unnest(string_to_array(trim(trailing E'\n' FROM f3_row_pack_parts('m17b')), E'\n')) line
WHERE line <> '';
SELECT count(*) = 0 AS m17b_check_clean FROM sift.check('m17b', true);
SELECT count(*) = (20000 - 41 * 64 + 1500) AS m17b_rows_ok FROM m17b;
SELECT f3_row_pack_policy(40) = 100000 AS m17b_policy_restored;

DROP TABLE m17a, m17b;
DROP FUNCTION f3_answer(text), f3_preagg_same(text), f3_point_keys(regclass), f3_row_pack_parts(regclass), f3_row_pack_policy(int);
RESET ALL;

\pset format unaligned
SET sift.async_maintenance = off;
\ir test/common/sql/col/f2/cow_workload.sql
CALL pg_temp.cow_churn(3999, 0, 0);
SELECT sift._test_f2_cd_reads() AS before_reads \gset
CALL pg_temp.cow_churn(1, 0, 0, 4000);
SELECT sift._test_f2_cd_reads() - :before_reads <= 4 AS bounded_delta_reads;
DROP VIEW pg_temp.cow_space;
DROP TABLE cow_rows;
\pset format aligned
RESET ALL;

DROP EXTENSION pg_sift_helpers, pg_sift_test, pg_sift;
