-- Format 2.3 Track A3: CDDIR v2 (bit 26) & DV v2 (bit 27)
-- Proves O(1) negative granule lookup, DSM sharing across parallel workers,
-- and exact parity across inserts, updates, deletes, rollbacks, and compaction.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET maintenance_work_mem = '4MB';
SET max_parallel_maintenance_workers = 0;

CREATE FUNCTION pg_temp.cddir_dv_v2_counters()
RETURNS bigint[] LANGUAGE C AS 'pg_sift', 'sift_test_f2_cddir_dv_v2_counters';

CREATE TABLE facts (
    id int NOT NULL,
    dim_id int NOT NULL,
    amount int NOT NULL
) WITH (autovacuum_enabled = false, fillfactor = 100);

INSERT INTO facts
SELECT i, i % 8, i * 10
FROM generate_series(1, 4096) i;

CREATE INDEX facts_idx ON facts USING sift_col (id, dim_id, amount)
    WITH (key_order = 'id', track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) facts;

-- 1. DV v2: sparse deletes on edge granules (granules 0..1 and 62..63), plus delta-tail append
DELETE FROM facts WHERE id <= 64 OR id >= 4033;
VACUUM (INDEX_CLEANUP ON) facts;
DELETE FROM facts WHERE id IN (65, 66, 4031, 4032);
VACUUM (INDEX_CLEANUP ON) facts;

SELECT format_minor >= 3 AS f23_minor,
       (compat_flags & (1::bigint << 27)) <> 0 AS has_dv_v2
FROM sift._test_f2_meta_caps('facts_idx');

-- Clear counters and probe an untouched middle granule via index scan:
-- DV v2 bitmap proves the granule clean in O(1) without loading the full DV.
SELECT pg_temp.cddir_dv_v2_counters() IS NOT NULL AS counters_reset;
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET sift.enable_col_scan = on;
SET max_parallel_workers_per_gather = 0;

SELECT count(*), sum(amount) FROM facts WHERE id BETWEEN 2000 AND 2020;

WITH c AS (SELECT pg_temp.cddir_dv_v2_counters() AS v)
SELECT v[3] > 0 AS dv_v2_neg_hit FROM c;

-- 2. CDDIR v2: sift_table with sparse updates spanning distant edge granules across > 4 delta pages
CREATE TABLE facts_tbl (
    id int PRIMARY KEY,
    dim_id int NOT NULL,
    amount int NOT NULL,
    note text NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);

INSERT INTO facts_tbl
SELECT i, i % 8, i * 10, repeat('x', 80) || i
FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE) facts_tbl;

-- Update edge granules (0..3 and 60..63) with ~120B payloads so chain exceeds 4 pages -> CDDIR v2
UPDATE facts_tbl SET amount = amount + 1, note = repeat('y', 90) || id
WHERE id <= 256 OR id >= 3841;

-- Also apply sparse deletes to edge granules of facts_tbl to exercise DV v2 + CDDIR v2 together
DELETE FROM facts_tbl WHERE id <= 32 OR id >= 4065;
DELETE FROM facts_tbl WHERE id IN (33, 34, 4063, 4064);

SELECT format_minor >= 3 AS f23_minor,
       (compat_flags & (1::bigint << 26)) <> 0 AS has_cddir_v2,
       (compat_flags & (1::bigint << 27)) <> 0 AS has_dv_v2
FROM sift._test_f2_meta_caps('facts_tbl');

-- Mirror identical mutations into a plain heap reference table for exact parity
CREATE TABLE facts_ref (
    id int PRIMARY KEY,
    dim_id int NOT NULL,
    amount int NOT NULL,
    note text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts_ref SELECT i, i % 8, i * 10, repeat('x', 80) || i FROM generate_series(1, 4096) i;
UPDATE facts_ref SET amount = amount + 1, note = repeat('y', 90) || id WHERE id <= 256 OR id >= 3841;
DELETE FROM facts_ref WHERE id <= 32 OR id >= 4065;
DELETE FROM facts_ref WHERE id IN (33, 34, 4063, 4064);

-- Probe untouched middle granule on facts_tbl: CDDIR v2 coverage skips delta page reads
SELECT pg_temp.cddir_dv_v2_counters() IS NOT NULL AS counters_reset;
SELECT count(*), sum(amount) FROM facts_tbl WHERE id BETWEEN 2000 AND 2020;

WITH c AS (SELECT pg_temp.cddir_dv_v2_counters() AS v)
SELECT v[1] > 0 AS cddir_v2_neg_hit, v[3] > 0 AS dv_v2_neg_hit FROM c;

-- 3. Parallel scan DSM sharing across workers (serial vs parallel vs heap parity)
CREATE TABLE dim_entities (
    dim_id int PRIMARY KEY,
    label text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO dim_entities SELECT i, 'd' || i FROM generate_series(0, 7) i;
VACUUM (FREEZE, ANALYZE) dim_entities;

SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET max_parallel_workers_per_gather = 2;

SELECT pg_temp.cddir_dv_v2_counters() IS NOT NULL AS counters_reset;

SELECT d.dim_id, count(*) AS cnt, sum(f.amount) AS total
FROM facts_tbl f
JOIN dim_entities d ON d.dim_id = f.dim_id
GROUP BY d.dim_id
ORDER BY d.dim_id;

WITH c AS (SELECT pg_temp.cddir_dv_v2_counters() AS v)
SELECT v[2] > 0 AS cddir_dsm_shared FROM c;

CREATE TEMP TABLE par_res AS
SELECT dim_id, count(*) AS cnt, sum(amount) AS total
FROM facts_tbl
GROUP BY dim_id;

SET max_parallel_workers_per_gather = 0;
CREATE TEMP TABLE ser_res AS
SELECT dim_id, count(*) AS cnt, sum(amount) AS total
FROM facts_tbl
GROUP BY dim_id;

SELECT NOT EXISTS (SELECT * FROM par_res EXCEPT ALL SELECT * FROM ser_res)
   AND NOT EXISTS (SELECT * FROM ser_res EXCEPT ALL SELECT * FROM par_res) AS par_eq_ser,
       NOT EXISTS (SELECT * FROM par_res EXCEPT ALL SELECT dim_id, count(*), sum(amount) FROM facts_ref GROUP BY dim_id)
   AND NOT EXISTS (SELECT dim_id, count(*), sum(amount) FROM facts_ref GROUP BY dim_id EXCEPT ALL SELECT * FROM par_res) AS par_eq_ref;

-- 4. Rolled-back transaction + committed inserts/updates/deletes + compaction parity
BEGIN;
INSERT INTO facts_tbl VALUES (5001, 1, 99999, 'rb1'), (5002, 2, 88888, 'rb2');
UPDATE facts_tbl SET amount = amount + 500 WHERE id IN (50, 2000, 4050);
DELETE FROM facts_tbl WHERE id IN (51, 2001, 4051);
ROLLBACK;

INSERT INTO facts_tbl VALUES (5010, 3, 1234, 'ins1'), (5011, 4, 5678, 'ins2');
INSERT INTO facts_ref VALUES (5010, 3, 1234, 'ins1'), (5011, 4, 5678, 'ins2');
UPDATE facts_tbl SET amount = amount + 77 WHERE id IN (52, 2005, 4052);
UPDATE facts_ref SET amount = amount + 77 WHERE id IN (52, 2005, 4052);
DELETE FROM facts_tbl WHERE id IN (53, 2006, 4053);
DELETE FROM facts_ref WHERE id IN (53, 2006, 4053);

-- Parity before compaction (parallel)
SET max_parallel_workers_per_gather = 2;
SELECT NOT EXISTS (
    SELECT dim_id, count(*), sum(amount) FROM facts_tbl GROUP BY dim_id
    EXCEPT ALL
    SELECT dim_id, count(*), sum(amount) FROM facts_ref GROUP BY dim_id
) AND NOT EXISTS (
    SELECT dim_id, count(*), sum(amount) FROM facts_ref GROUP BY dim_id
    EXCEPT ALL
    SELECT dim_id, count(*), sum(amount) FROM facts_tbl GROUP BY dim_id
) AS parity_pre_compact;

-- Compact / fold deltas and DVs
VACUUM (FREEZE) facts_tbl;
VACUUM (FREEZE) facts;

-- Parity after compaction (both facts_tbl and facts index)
SELECT NOT EXISTS (
    SELECT dim_id, count(*), sum(amount) FROM facts_tbl GROUP BY dim_id
    EXCEPT ALL
    SELECT dim_id, count(*), sum(amount) FROM facts_ref GROUP BY dim_id
) AND NOT EXISTS (
    SELECT dim_id, count(*), sum(amount) FROM facts_ref GROUP BY dim_id
    EXCEPT ALL
    SELECT dim_id, count(*), sum(amount) FROM facts_tbl GROUP BY dim_id
) AS parity_post_compact;

CREATE TEMP TABLE idx_res AS
SELECT dim_id, count(*) AS cnt, sum(amount) AS total
FROM facts
GROUP BY dim_id;

SET sift.enable_agg = off;
SET sift.enable_col_scan = off;
SELECT NOT EXISTS (
    SELECT * FROM idx_res
    EXCEPT ALL
    SELECT dim_id, count(*), sum(amount) FROM facts GROUP BY dim_id
) AND NOT EXISTS (
    SELECT dim_id, count(*), sum(amount) FROM facts GROUP BY dim_id
    EXCEPT ALL
    SELECT * FROM idx_res
) AS idx_parity_post_compact;

SELECT 'coverage visits', count(*) = 29 AND sum(backend_visits) > 0 FROM sift._test_phases()
WHERE phase_id = 'table.delta.coverage' AND unit = 'count' AND resource_id IN (
    'agg_morsel_set_cdview.visits',
    'cddir_chain_entries.visits',
    'cddir_chain_entries_cov.visits',
    'cddir_chain_walk.visits',
    'cddir_read_entries.visits',
    'cddir_read_entries_cov.visits',
    'cddir_read_selected.visits',
    'cov_append_buf.visits',
    'cov_batches_extract.visits',
    'cov_can_widen_last.visits',
    'cov_chunk_take.visits',
    'cov_extract_records.visits',
    'cov_find_exact.visits',
    'cov_for_gen.visits',
    'cov_format_page_gen.visits',
    'cov_granule_dirty.visits',
    'cov_mark_pages.visits',
    'cov_page_check.visits',
    'cov_page_widen_last.visits',
    'cov_promote_entries.visits',
    'cov_sort_merge.visits',
    'dv_base_crc.visits',
    'dv_prepare_delta.visits',
    'dv_read_cov_pages.visits',
    'dv_read_coverage.visits',
    'dv_v2_dirty_granules.visits',
    'grow_blks.visits',
    'par_read_cdview.visits',
    'read_dir_chain.visits'
);

RESET ALL;
DROP TABLE idx_res;
DROP TABLE par_res;
DROP TABLE ser_res;
DROP TABLE dim_entities;
DROP TABLE facts_ref;
DROP TABLE facts_tbl;
DROP TABLE facts;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
