\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.enable_agg = on;
SET sift.enable_scan = on;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET maintenance_work_mem = '16MB';

CREATE FUNCTION pg_temp.except_all_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  a text[];
  b text[];
  diffs bigint;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  EXECUTE format('SELECT ARRAY(SELECT r::text FROM (%s) r)', q) INTO a;
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  EXECUTE format('SELECT ARRAY(SELECT r::text FROM (%s) r)', q) INTO b;
  SELECT count(*) INTO diffs FROM (
    (SELECT x FROM unnest(a) x EXCEPT ALL SELECT x FROM unnest(b) x)
    UNION ALL
    (SELECT x FROM unnest(b) x EXCEPT ALL SELECT x FROM unnest(a) x)
  ) d;
  RETURN cardinality(b) > 0 AND diffs = 0;
END $$;

-- 1. Permanent 256-granule fixture (f2_granule_rows=64 -> 16,384 rows in 1 L1 part).
CREATE TABLE facts (
  id int PRIMARY KEY,
  grp_id int NOT NULL,
  cat text NOT NULL,
  m1 int NOT NULL,
  m2 float8 NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (id, grp_id, cat, m1, m2)
SELECT g,
       (g % 8) + 1,
       'c' || ((g / 8) % 4),
       (g % 97) + 1,
       ((g % 53) + 1) * 0.5
FROM generate_series(0, 16383) g;

CREATE INDEX facts_col ON facts USING sift_col (id, grp_id, cat, m1, m2)
WITH (key_order = 'id', preagg = 'off', track_changes = 'id');

VACUUM (FREEZE, ANALYZE) facts;

SELECT 'base_256', count(*) = 1 AS single_part, sum(granules) = 256 AS gran_256
FROM sift.parts('facts_col') WHERE kind = 'immutable';

SELECT sift._test_f2_preagg_dir_stats(true) \g /dev/null
CREATE INDEX facts_pa ON facts USING sift_preagg (grp_id, cat)
WITH (granularity = 'granule', measures = 'sum(m1), avg(m2)', refresh = 'manual');

SELECT payload_bytes_written AS full_256_bytes
FROM sift._test_f2_preagg_dir_stats(true) \gset

-- One granule's share: the bytes of a fresh build over one granule of the same rows. A one-granule rewrite writes
-- that share plus its delta part's delete vector, ledger record and header (under 1 KiB), however many granules the index has.
-- A 64-row part stores 'c0'..'c3' as a prefix and a number (its payload then keeps a dictionary of its own), a 16,384-row
-- part as dictionary codes: the categories here are two letters, which this part also codes by its dictionary.
CREATE TABLE facts_1g (LIKE facts) WITH (autovacuum_enabled = false);
INSERT INTO facts_1g SELECT id, grp_id, 'c' || chr(97 + (id / 8) % 4), m1, m2 FROM facts WHERE id < 64;
CREATE INDEX facts_1g_col ON facts_1g USING sift_col (id, grp_id, cat, m1, m2)
WITH (key_order = 'id', preagg = 'off', track_changes = 'id');
VACUUM (FREEZE, ANALYZE) facts_1g;
SELECT sift._test_f2_preagg_dir_stats(true) \g /dev/null
CREATE INDEX facts_1g_pa ON facts_1g USING sift_preagg (grp_id, cat)
WITH (granularity = 'granule', measures = 'sum(m1), avg(m2)', refresh = 'manual');
SELECT payload_bytes_written + 1024 AS one_granule_write_max
FROM sift._test_f2_preagg_dir_stats(true) \gset
SELECT 'one_granule_share', :one_granule_write_max * 4 < :full_256_bytes AS share_below_full;

SELECT 'initial_256_fmt', f.major || '.' || f.minor AS fmt
FROM sift.index_format('facts_pa') f;

-- 1a. Packed DV single dirty granule (granule 128 -> id = 8192):
--     Streamed ledger opens prior payload ONCE, rescans ONLY 64 rows, reuses 255 granules via slices.
DELETE FROM facts WHERE id = 8192;
VACUUM facts;

SELECT sift._test_f2_preagg_dir_stats(true) \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null

SELECT prior_payload_opens AS dv_opens_256,
       base_rows_rescanned AS dv_rows_256,
       payload_bytes_written AS dv_bytes_256,
       summary_granules_reused AS dv_reused_256
FROM sift._test_f2_preagg_dir_stats(true) \gset

SELECT 'dv_256_single_dirty',
       :dv_opens_256 = 1 AS single_open,
       :dv_rows_256 = 64 AS single_granule_rescan,
       :dv_reused_256 = 255 AS reused_255,
       :dv_bytes_256 > 0 AND :dv_bytes_256 <= :one_granule_write_max AS tiny_write;

SELECT 'dv_256_parity', pg_temp.except_all_parity($$
  SELECT grp_id, cat, count(*), sum(m1), round(avg(m2)::numeric, 6)
  FROM facts GROUP BY grp_id, cat ORDER BY grp_id, cat
$$);

SELECT 'dv_256_check', count(*) = 0 AS zero_bad
FROM sift.check('facts_pa', true);

-- 1b. Second dirty granule inside the clean suffix slice (granule 200 -> id = 12800):
--     Re-splits the suffix slice cleanly with 1 open, 64 rows rescanned, 255 reused.
DELETE FROM facts WHERE id = 12800;
VACUUM facts;

SELECT sift._test_f2_preagg_dir_stats(true) \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null

SELECT 'dv_256_second_split',
       prior_payload_opens <= 3 AS bounded_opens,
       base_rows_rescanned = 64 AS single_granule_rescan,
       summary_granules_reused = 255 AS reused_255,
       payload_bytes_written > 0 AND payload_bytes_written <= :one_granule_write_max AS tiny_write
FROM sift._test_f2_preagg_dir_stats(true);

SELECT 'dv_256_second_parity', pg_temp.except_all_parity($$
  SELECT grp_id, cat, count(*), sum(m1), round(avg(m2)::numeric, 6)
  FROM facts GROUP BY grp_id, cat ORDER BY grp_id, cat
$$);

SELECT 'dv_256_second_check', count(*) = 0 AS zero_bad
FROM sift.check('facts_pa', true);

-- 2. Packed CD (col_delta) single dirty granule on permanent 256-granule sift_table.
CREATE TABLE facts_tbl (
  id int PRIMARY KEY,
  grp_id int NOT NULL,
  cat text NOT NULL,
  m1 int NOT NULL,
  m2 float8 NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);

INSERT INTO facts_tbl (id, grp_id, cat, m1, m2)
SELECT g,
       (g % 8) + 1,
       'c' || ((g / 8) % 4),
       (g % 97) + 1,
       ((g % 53) + 1) * 0.5
FROM generate_series(0, 16383) g;

SELECT sift.promote('facts_tbl') >= 0 AS tbl_promoted;
VACUUM (FREEZE, ANALYZE) facts_tbl;

CREATE INDEX facts_tbl_pa ON facts_tbl USING sift_preagg (grp_id, cat)
WITH (granularity = 'granule', measures = 'sum(m1), avg(m2)', refresh = 'manual');

UPDATE facts_tbl SET m1 = m1 + 100 WHERE id = 8192;

SELECT sift._test_f2_preagg_dir_stats(true) \g /dev/null
SELECT sift.maintain('facts_tbl_pa') \g /dev/null

SELECT 'cd_256_single_dirty',
       prior_payload_opens = 1 AS single_open,
       base_rows_rescanned = 64 AS single_granule_rescan,
       summary_granules_reused = 255 AS reused_255,
       payload_bytes_written > 0 AND payload_bytes_written <= :one_granule_write_max AS tiny_write
FROM sift._test_f2_preagg_dir_stats(true);

SELECT 'cd_256_parity', pg_temp.except_all_parity($$
  SELECT grp_id, cat, count(*), sum(m1), round(avg(m2)::numeric, 6)
  FROM facts_tbl GROUP BY grp_id, cat ORDER BY grp_id, cat
$$);

SELECT 'cd_256_check', count(*) = 0 AS zero_bad
FROM sift.check('facts_tbl_pa', true);

-- 3. 16 / 64 / 256-granule scaling invariance (constant base_rows_rescanned & payload_bytes_written).
CREATE TABLE facts_16 (
  id int PRIMARY KEY,
  grp_id int NOT NULL,
  cat text NOT NULL,
  m1 int NOT NULL,
  m2 float8 NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_16 (id, grp_id, cat, m1, m2)
SELECT g, (g % 8) + 1, 'c' || ((g / 8) % 4), (g % 97) + 1, ((g % 53) + 1) * 0.5
FROM generate_series(0, 1023) g;

CREATE INDEX facts_16_col ON facts_16 USING sift_col (id, grp_id, cat, m1, m2)
WITH (key_order = 'id', preagg = 'off', track_changes = 'id');
VACUUM (FREEZE, ANALYZE) facts_16;
CREATE INDEX facts_16_pa ON facts_16 USING sift_preagg (grp_id, cat)
WITH (granularity = 'granule', measures = 'sum(m1), avg(m2)', refresh = 'manual');

DELETE FROM facts_16 WHERE id = 512;
VACUUM facts_16;
SELECT sift._test_f2_preagg_dir_stats(true) \g /dev/null
SELECT sift.maintain('facts_16_pa') \g /dev/null
SELECT prior_payload_opens AS opens_16,
       base_rows_rescanned AS rows_16,
       payload_bytes_written AS bytes_16,
       summary_granules_reused AS reused_16
FROM sift._test_f2_preagg_dir_stats(true) \gset

CREATE TABLE facts_64 (
  id int PRIMARY KEY,
  grp_id int NOT NULL,
  cat text NOT NULL,
  m1 int NOT NULL,
  m2 float8 NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_64 (id, grp_id, cat, m1, m2)
SELECT g, (g % 8) + 1, 'c' || ((g / 8) % 4), (g % 97) + 1, ((g % 53) + 1) * 0.5
FROM generate_series(0, 4095) g;

CREATE INDEX facts_64_col ON facts_64 USING sift_col (id, grp_id, cat, m1, m2)
WITH (key_order = 'id', preagg = 'off', track_changes = 'id');
VACUUM (FREEZE, ANALYZE) facts_64;
CREATE INDEX facts_64_pa ON facts_64 USING sift_preagg (grp_id, cat)
WITH (granularity = 'granule', measures = 'sum(m1), avg(m2)', refresh = 'manual');

DELETE FROM facts_64 WHERE id = 2048;
VACUUM facts_64;
SELECT sift._test_f2_preagg_dir_stats(true) \g /dev/null
SELECT sift.maintain('facts_64_pa') \g /dev/null
SELECT prior_payload_opens AS opens_64,
       base_rows_rescanned AS rows_64,
       payload_bytes_written AS bytes_64,
       summary_granules_reused AS reused_64
FROM sift._test_f2_preagg_dir_stats(true) \gset

SELECT 'scaling_invariance_16_64_256',
       :opens_16 = 1 AND :opens_64 = 1 AND :dv_opens_256 = 1 AS all_single_open,
       :rows_16 = 64 AND :rows_64 = 64 AND :dv_rows_256 = 64 AS constant_rows_rescanned,
       greatest(:bytes_16, :bytes_64, :dv_bytes_256) <= 2048
         AND :dv_bytes_256 <= :one_granule_write_max AS constant_bytes_written,
       :reused_16 = 15 AND :reused_64 = 63 AND :dv_reused_256 = 255 AS exact_reused_counts;

-- 4. Multi-slice last-reference retirement & snapshot safety (no premature extent reclaim).
CREATE TABLE facts_ret (
  id int PRIMARY KEY,
  grp_id int NOT NULL,
  m1 int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_ret (id, grp_id, m1)
SELECT g, (g % 4) + 1, (g % 31) + 1
FROM generate_series(0, 255) g;

CREATE INDEX facts_ret_col ON facts_ret USING sift_col (id, grp_id, m1)
WITH (key_order = 'id', preagg = 'off', track_changes = 'id');
VACUUM (FREEZE, ANALYZE) facts_ret;
CREATE INDEX facts_ret_pa ON facts_ret USING sift_preagg (grp_id)
WITH (granularity = 'granule', measures = 'sum(m1)', refresh = 'manual');

-- Split into 3 logical ranges: [0,1) slice -> P0, [1,2) new P1, [2,4) slice -> P0.
DELETE FROM facts_ret WHERE id = 64;
VACUUM facts_ret;
SELECT sift.maintain('facts_ret_pa') \g /dev/null

-- Replace suffix slice [2,4) while prefix slice [0,1) STILL references P0!
-- P0 MUST remain intact and NOT be prematurely retired.
DELETE FROM facts_ret WHERE id IN (128, 192);
VACUUM facts_ret;
SELECT sift.maintain('facts_ret_pa') \g /dev/null

SELECT 'ret_partial_keep',
       pg_temp.except_all_parity('SELECT grp_id, count(*), sum(m1) FROM facts_ret GROUP BY grp_id ORDER BY grp_id') AS parity,
       (SELECT count(*) = 0 FROM sift.check('facts_ret_pa', true)) AS check_ok;

-- Now replace the final remaining slice [0,1) -> last reference to P0 drops; P0 retires cleanly.
DELETE FROM facts_ret WHERE id = 0;
VACUUM facts_ret;
SELECT sift.maintain('facts_ret_pa') \g /dev/null

SELECT 'ret_last_ref_retire',
       pg_temp.except_all_parity('SELECT grp_id, count(*), sum(m1) FROM facts_ret GROUP BY grp_id ORDER BY grp_id') AS parity,
       (SELECT count(*) = 0 FROM sift.check('facts_ret_pa', true)) AS check_ok;

DROP TABLE facts_ret, facts_64, facts_16, facts_tbl, facts_1g, facts;
DROP EXTENSION pg_sift_test, pg_sift;
