-- Deterministic manifest_drop_snap delivery during CoW col_delta_dir commit and read fallback when SHM snapshot drop fails.
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
\set VERBOSITY terse

CREATE SCHEMA f2cdd_ds;
SET search_path = f2cdd_ds, public;

CREATE TABLE o (id int PRIMARY KEY, status int, notes text) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE oh (LIKE o INCLUDING ALL) USING heap;
INSERT INTO o SELECT i, 0, 'r' || i FROM generate_series(1, 500) i;
INSERT INTO oh SELECT * FROM o;

CREATE FUNCTION same_rows() RETURNS bool LANGUAGE sql AS $$
	SELECT NOT EXISTS (SELECT * FROM o EXCEPT ALL SELECT * FROM oh)
	   AND NOT EXISTS (SELECT * FROM oh EXCEPT ALL SELECT * FROM o) $$;

-- Populate SHM snapshot V1 before CoW col_delta directory creation.
SET enable_seqscan = off;
SELECT count(*) AS warm_up FROM o WHERE id >= 1;
RESET enable_seqscan;

-- First batch builds a col_delta directory (> 4 pages) and bumps V1 -> V2, leaving V1 cached with HAS_SNAP = 0.
UPDATE o SET status = 11, notes = 'cow1 ' || repeat(md5(id::text), 20) WHERE id <= 80;
UPDATE oh SET status = 11, notes = 'cow1 ' || repeat(md5(id::text), 20) WHERE id <= 80;

-- SeqScan compares against heap twin without touching plan_cache (leaves V1 in current_snap_dp, HAS_SNAP = 0).
SELECT same_rows() AS seq_agree_before_fault;

-- Read-only index/bitmap scans must fall back to private memory without dropping V1 or raising manifest_drop_snap.
BEGIN;
SET LOCAL sift.test_dsm_fail = 'manifest_drop_snap';
SET LOCAL enable_seqscan = off;
SELECT count(*) AS idx_dropsnap_rows FROM o WHERE id >= 1;
ROLLBACK;

-- BitmapHeapScan UPDATE must succeed and stage the CoW col_delta dir update; manifest_drop_snap must fire at COMMIT.
BEGIN;
SET LOCAL sift.test_dsm_fail = 'manifest_drop_snap';
UPDATE o SET status = 99, notes = 'drop1 ' || repeat(md5(id::text), 20) WHERE id BETWEEN 81 AND 160;
COMMIT;

SELECT count(*) = 0 AS clean_after_fault FROM sift.check('o'::regclass, true);
UPDATE o SET status = 12, notes = 'cow2 ' || repeat(md5(id::text), 20) WHERE id BETWEEN 81 AND 160;
UPDATE oh SET status = 12, notes = 'cow2 ' || repeat(md5(id::text), 20) WHERE id BETWEEN 81 AND 160;
SELECT same_rows() AS seq_agree_after_fault;
SET enable_seqscan = off;
SELECT count(*) AS idx_rows_after_fault, count(*) FILTER (WHERE status = 12) AS idx_status12 FROM o WHERE id >= 1;
RESET enable_seqscan;
SELECT count(*) = 0 AS clean_after_followup FROM sift.check('o'::regclass, true);

DROP SCHEMA f2cdd_ds CASCADE;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
