\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET sift.async_maintenance = off;
SET sift.test_agg_par_min_rows = 0;
SET min_parallel_table_scan_size = 0;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET jit = off;

-- Neutral domain table: facts (historical finalized parts + recent L0 slab)
CREATE TABLE facts (id int, ts date, val int) WITH (autovacuum_enabled = false);
CREATE INDEX facts_idx ON facts USING sift_col (id, ts, val) WITH (key_order = 'id');

-- Helper: exact parity between sift scan and stock heap SeqScan
CREATE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    n_diff bigint;
    n_sift bigint;
BEGIN
    SET LOCAL enable_seqscan = off;
    SET LOCAL enable_bitmapscan = off;
    EXECUTE 'CREATE TEMP TABLE _p_sift ON COMMIT DROP AS ' || q;
    SET LOCAL enable_seqscan = on;
    SET LOCAL enable_indexscan = off;
    SET LOCAL enable_indexonlyscan = off;
    SET LOCAL enable_bitmapscan = off;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE _p_heap ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO n_sift FROM _p_sift;
    SELECT count(*) INTO n_diff FROM (
        (TABLE _p_sift EXCEPT ALL TABLE _p_heap)
        UNION ALL
        (TABLE _p_heap EXCEPT ALL TABLE _p_sift)
    ) d;
    DROP TABLE _p_sift;
    DROP TABLE _p_heap;
    RETURN format('rows=%s diff=%s', n_sift, n_diff);
END $$;

-- Helper: run index-only scan and return shared buffer hits + reads + prune counters
CREATE FUNCTION pg_temp.probe_ios(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    p jsonb;
    sh bigint;
    sr bigint;
    hf bigint;
    pc bigint[];
BEGIN
    SET LOCAL enable_seqscan = off;
    SET LOCAL enable_bitmapscan = off;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL max_parallel_workers_per_gather = 0;
    -- Warm once so plan cache & metadata are resident
    EXECUTE q;
    PERFORM sift._test_f2_prune_counters(true);
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO p;
    pc := sift._test_f2_prune_counters(true);
    SELECT coalesce((p->0->'Plan'->>'Shared Hit Blocks')::bigint, 0),
           coalesce((p->0->'Plan'->>'Shared Read Blocks')::bigint, 0),
           coalesce((p->0->'Plan'->>'Heap Fetches')::bigint, 0)
      INTO sh, sr, hf;
    RETURN format('blks=%s heap_fetches=%s parts_read=%s parts_tskip=%s part_tskip=%s',
                  sh + sr, hf, pc[1], pc[2], pc[3]);
END $$;

-- 1. Historical rows (2020-01) flushed into a finalized part
INSERT INTO facts
SELECT i, DATE '2020-01-01' + (i % 28), i * 10
FROM generate_series(1, 300) i;
SELECT sift._test_f2_stage_flush('facts_idx') IS NOT NULL AS flushed_stage;
SELECT bool_and(sift._test_f2_slab_flush('facts_idx', part_id, key_lo)) AS flushed_hist
FROM sift._test_f2_partitions('facts_idx');
VACUUM facts;
ANALYZE facts;

-- 2. Recent rows (2026-06) kept in L0 (heap-ref / slab), disjoint from 2019 and 2020
INSERT INTO facts
SELECT 1000 + i, DATE '2026-06-01' + (i % 5), i
FROM generate_series(1, 40) i;
SELECT sift._test_f2_stage_flush('facts_idx') IS NOT NULL AS flushed_l0_1;
SELECT count(*) FILTER (WHERE has_slab) AS slabs_live FROM sift._test_f2_partitions('facts_idx');

-- Disjoint completely (2019): partition must be time-skipped (part_tskip=1), only 1 PTAL page touched (blks=1, heap_fetches=0)
SELECT 'disjoint_2019: ' || pg_temp.probe_ios(
    'SELECT id, ts, val FROM facts WHERE ts BETWEEN DATE ''2019-01-01'' AND DATE ''2019-12-31''');

-- Historical window matching finalized part (2020-01), disjoint from L0 (2026-06):
-- must have exact parity and zero heap fetches (L0 heap-refs not read)
SELECT 'hist_2020_parity: ' || pg_temp.check_parity(
    'SELECT id, ts, val FROM facts WHERE ts BETWEEN DATE ''2020-01-01'' AND DATE ''2020-01-31'' ORDER BY id');
SELECT 'hist_2020_ios: ' || pg_temp.probe_ios(
    'SELECT id, ts, val FROM facts WHERE ts BETWEEN DATE ''2020-01-01'' AND DATE ''2020-01-31''');

-- Disjoint key range (id 5000..5100): must prune L0 by key bounds too (blks <= 1, heap_fetches=0)
SELECT 'disjoint_key: ' || pg_temp.probe_ios(
    'SELECT id, ts, val FROM facts WHERE id BETWEEN 5000 AND 5100');

-- Overlapping L0 window (2026-06) + aggregate + ordered + parallel
SELECT 'overlap_2026: ' || pg_temp.check_parity(
    'SELECT id, ts, val FROM facts WHERE ts BETWEEN DATE ''2026-06-01'' AND DATE ''2026-06-10'' ORDER BY id');
SELECT 'overlap_agg: ' || pg_temp.check_parity(
    'SELECT count(*), sum(val) FROM facts WHERE ts BETWEEN DATE ''2020-01-01'' AND DATE ''2020-01-31''');
SELECT 'overlap_agg_all: ' || pg_temp.check_parity(
    'SELECT count(*), sum(val) FROM facts WHERE ts BETWEEN DATE ''2026-06-01'' AND DATE ''2026-06-10''');

-- 3. Same-page append widening (2026-07) + fused UPDATE/DELETE + NULL time
INSERT INTO facts VALUES (1100, DATE '2026-07-15', 777), (1101, NULL, 888);
SELECT sift._test_f2_stage_flush('facts_idx') IS NOT NULL AS flushed_widen;
UPDATE facts SET val = val + 1 WHERE id = 1005;
DELETE FROM facts WHERE id = 1006;
SELECT sift._test_f2_stage_flush('facts_idx') IS NOT NULL AS flushed_dml;

SELECT 'widen_2026_07: ' || pg_temp.check_parity(
    'SELECT id, ts, val FROM facts WHERE ts = DATE ''2026-07-15'' ORDER BY id');
SELECT 'widen_null_ts: ' || pg_temp.check_parity(
    'SELECT id, ts, val FROM facts WHERE ts IS NULL ORDER BY id');
SELECT 'widen_disjoint_2019: ' || pg_temp.probe_ios(
    'SELECT id, ts, val FROM facts WHERE ts BETWEEN DATE ''2019-01-01'' AND DATE ''2019-12-31''');

-- 4. Rolled-back insert into L0: conservative bounds remain sound, aborted rows invisible
BEGIN;
INSERT INTO facts VALUES (1200, DATE '2026-08-01', 999);
SELECT sift._test_f2_stage_flush('facts_idx') IS NOT NULL AS flushed_abort;
ROLLBACK;
SELECT 'after_rollback_2026_08: ' || pg_temp.check_parity(
    'SELECT id, ts, val FROM facts WHERE ts = DATE ''2026-08-01''');
SELECT 'after_rollback_2019: ' || pg_temp.probe_ios(
    'SELECT id, ts, val FROM facts WHERE ts BETWEEN DATE ''2019-01-01'' AND DATE ''2019-12-31''');

-- 5. Hot sharded L0 promotion (href=true), sharded append, disjoint prune, then flush/drain
SELECT sift._test_f2_l0_hot_promote('facts_idx'::regclass, true) AS promoted_hot;
INSERT INTO facts VALUES (1300, DATE '2026-09-01', 123), (1301, DATE '2026-09-02', 456);
SELECT sift._test_f2_stage_flush('facts_idx') IS NOT NULL AS flushed_hot;
SELECT 'hot_disjoint_2019: ' || pg_temp.probe_ios(
    'SELECT id, ts, val FROM facts WHERE ts BETWEEN DATE ''2019-01-01'' AND DATE ''2019-12-31''');
SELECT 'hot_overlap_2026_09: ' || pg_temp.check_parity(
    'SELECT id, ts, val FROM facts WHERE ts BETWEEN DATE ''2026-09-01'' AND DATE ''2026-09-10'' ORDER BY id');

-- Flush/drain sharded L0 and verify bounds shrink cleanly
SELECT bool_and(sift._test_f2_slab_flush('facts_idx', part_id, key_lo)) AS flushed_hot_drain
FROM sift._test_f2_partitions('facts_idx');
SELECT 'post_drain_all: ' || pg_temp.check_parity(
    'SELECT count(*), sum(val) FROM facts');

-- 6. Parallel scan parity with L0 present
INSERT INTO facts VALUES (1400, DATE '2026-10-01', 50);
SELECT sift._test_f2_stage_flush('facts_idx') IS NOT NULL AS flushed_par;
SET max_parallel_workers_per_gather = 2;
SET parallel_leader_participation = off;
SELECT 'par_disjoint_2020: ' || pg_temp.check_parity(
    'SELECT count(*), sum(val) FROM facts WHERE ts BETWEEN DATE ''2020-01-01'' AND DATE ''2020-01-31''');
SELECT 'par_overlap_2026_10: ' || pg_temp.check_parity(
    'SELECT count(*), sum(val) FROM facts WHERE ts = DATE ''2026-10-01''');
RESET max_parallel_workers_per_gather;
RESET parallel_leader_participation;

-- 7. sift_table: historical part + recent L0 slab
CREATE TABLE facts_tbl (id int, ts date, val int) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE facts_ref (id int, ts date, val int);
INSERT INTO facts_tbl SELECT i, DATE '2020-01-01' + (i % 28), i * 10 FROM generate_series(1, 300) i;
INSERT INTO facts_ref SELECT i, DATE '2020-01-01' + (i % 28), i * 10 FROM generate_series(1, 300) i;
VACUUM facts_tbl;
INSERT INTO facts_tbl VALUES (1001, DATE '2026-06-01', 11), (1002, DATE '2026-06-02', 22);
INSERT INTO facts_ref VALUES (1001, DATE '2026-06-01', 11), (1002, DATE '2026-06-02', 22);
SELECT 'tbl_disjoint_2019_diff=' || count(*) FROM (
    (SELECT * FROM facts_tbl WHERE ts BETWEEN DATE '2019-01-01' AND DATE '2019-12-31'
     EXCEPT ALL
     SELECT * FROM facts_ref WHERE ts BETWEEN DATE '2019-01-01' AND DATE '2019-12-31')
    UNION ALL
    (SELECT * FROM facts_ref WHERE ts BETWEEN DATE '2019-01-01' AND DATE '2019-12-31'
     EXCEPT ALL
     SELECT * FROM facts_tbl WHERE ts BETWEEN DATE '2019-01-01' AND DATE '2019-12-31')
) d;
SELECT 'tbl_overlap_2026_diff=' || count(*) FROM (
    (SELECT * FROM facts_tbl WHERE ts BETWEEN DATE '2026-06-01' AND DATE '2026-06-10'
     EXCEPT ALL
     SELECT * FROM facts_ref WHERE ts BETWEEN DATE '2026-06-01' AND DATE '2026-06-10')
    UNION ALL
    (SELECT * FROM facts_ref WHERE ts BETWEEN DATE '2026-06-01' AND DATE '2026-06-10'
     EXCEPT ALL
     SELECT * FROM facts_tbl WHERE ts BETWEEN DATE '2026-06-01' AND DATE '2026-06-10')
) d;

DROP TABLE facts_tbl, facts_ref, facts;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
