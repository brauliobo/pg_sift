-- Wave 9 Track 4A: parallel grouped distinct local reduction (T4-1), parallel multi-distinct
-- shared-input fusion (T4-2), parallel spill reader handle pooling (T4-10), descending integer
-- bitmap retention (T4-14), radix distinct single-hash conversion (T4-15), and generic distinct
-- single-probe insertion (T4-16).
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=2048';
SET client_min_messages = warning;
SET max_parallel_workers = 8;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;

CREATE FUNCTION w9a_du_stats(
    OUT fused bigint, OUT converted bigint, OUT finished bigint, OUT accepted bigint,
    OUT buckets bigint, OUT largest bigint, OUT retained bigint, OUT allocated bigint,
    OUT used bigint, OUT peak bigint, OUT visits bigint, OUT probes bigint,
    OUT comparisons bigint, OUT sort_bound bigint, OUT sorted bigint, OUT emitted bigint
) AS '$libdir/pg_sift', 'sift_test_du_stats' LANGUAGE C;

-- Bidirectional EXCEPT ALL parity helper vs SET sift.enable_agg = off
CREATE FUNCTION w9a_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    diff_cnt bigint;
    old_agg text := current_setting('sift.enable_agg');
    old_par text := current_setting('max_parallel_workers_per_gather');
BEGIN
    EXECUTE 'CREATE TEMP TABLE _w9a_on AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('max_parallel_workers_per_gather', '0', true);
    EXECUTE 'CREATE TEMP TABLE _w9a_off AS ' || q;
    PERFORM set_config('sift.enable_agg', old_agg, true);
    PERFORM set_config('max_parallel_workers_per_gather', old_par, true);
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM _w9a_on EXCEPT ALL SELECT * FROM _w9a_off)
        UNION ALL
        (SELECT * FROM _w9a_off EXCEPT ALL SELECT * FROM _w9a_on)
    ) d;
    DROP TABLE _w9a_on, _w9a_off;
    RETURN diff_cnt = 0;
END $$;

CREATE FUNCTION w9a_explain(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, FORMAT JSON) ' || q INTO j;
    RETURN j::text;
END $$;

-- Dataset 1: high-duplicate grouped distinct + filtered multi-distinct + generic types
CREATE TABLE t_w9a (
    id  int,
    g0  int,
    g1  int,
    v0  int,
    v1  bigint,
    v2  bigint,
    f0  int,
    fl  float8,
    nm  numeric(12,2),
    tx  text
) WITH (autovacuum_enabled = false);

INSERT INTO t_w9a
SELECT
    i,
    i % 40,
    i % 7,
    CASE WHEN i % 29 = 0 THEN NULL ELSE (i * 13) % 16 END,
    (i * 37) % 1200,
    (i * 9973)::bigint % 100000,
    i % 5,
    CASE WHEN i % 31 = 0 THEN NULL ELSE ((i * 17) % 50)::float8 / 3.0 END,
    CASE WHEN i % 23 = 0 THEN NULL ELSE ((i * 19) % 70)::numeric / 10.0 END,
    CASE WHEN i % 37 = 0 THEN NULL ELSE 'val_' || ((i * 11) % 35)::text END
FROM generate_series(1, 32000) i;

CREATE INDEX t_w9a_col ON t_w9a USING sift_col (id, g0, g1, v0, v1, v2, f0, fl, nm, tx);
VACUUM (FREEZE, ANALYZE) t_w9a;

-- T4-1: Parallel grouped COUNT(DISTINCT) with high duplicate ratio (32000 rows, 40*16 = 640 unique pairs).
-- Local per-worker deduplication must keep transferred partial records well below row count.
SET max_parallel_workers_per_gather = 2;
SELECT
    pl ~ '"Node Type": "Gather"' AS is_parallel,
    substring(pl FROM '"Parallel Strategy": "([^"]*)"') IS NOT NULL AS has_strategy,
    coalesce(substring(pl FROM '"Partial Records Merged": ([0-9]+)')::bigint, 0) < 4000 AS bounded_records,
    w9a_parity('SELECT g0, count(DISTINCT v0) AS d0, count(*) AS c0 FROM t_w9a GROUP BY g0') AS parity_ok
FROM (
    SELECT w9a_explain('SELECT g0, count(DISTINCT v0) AS d0, count(*) AS c0 FROM t_w9a GROUP BY g0') AS pl
) s;

-- T4-2: Parallel multi-distinct sharing the same input with multiple FILTER clauses (ungrouped + grouped).
SELECT
    pl ~ '"Node Type": "Gather"' AS is_parallel,
    w9a_parity('SELECT count(DISTINCT v1) FILTER (WHERE f0 = 0) AS d0, count(DISTINCT v1) FILTER (WHERE f0 = 1) AS d1, count(DISTINCT v1) FILTER (WHERE f0 >= 2) AS d2, count(DISTINCT v1) AS d3 FROM t_w9a') AS parity_ok
FROM (
    SELECT w9a_explain('SELECT count(DISTINCT v1) FILTER (WHERE f0 = 0) AS d0, count(DISTINCT v1) FILTER (WHERE f0 = 1) AS d1, count(DISTINCT v1) FILTER (WHERE f0 >= 2) AS d2, count(DISTINCT v1) AS d3 FROM t_w9a') AS pl
) s;

SELECT
    pl ~ '"Node Type": "Gather"' AS is_parallel,
    w9a_parity('SELECT g0, count(DISTINCT v1) FILTER (WHERE f0 = 0) AS d0, count(DISTINCT v1) FILTER (WHERE f0 = 1) AS d1, count(DISTINCT v1) FILTER (WHERE f0 >= 2) AS d2, count(DISTINCT v1) AS d3 FROM t_w9a GROUP BY g0') AS parity_ok
FROM (
    SELECT w9a_explain('SELECT g0, count(DISTINCT v1) FILTER (WHERE f0 = 0) AS d0, count(DISTINCT v1) FILTER (WHERE f0 = 1) AS d1, count(DISTINCT v1) FILTER (WHERE f0 >= 2) AS d2, count(DISTINCT v1) AS d3 FROM t_w9a GROUP BY g0') AS pl
) s;

-- T4-10: Parallel grouped spill merge with constrained work_mem (pools worker spill handles across radix partitions).
SET work_mem = '1MB';
SELECT
    pl ~ '"Node Type": "Gather"' AS is_parallel,
    w9a_parity('SELECT id % 16000 AS k, count(*) AS c0, sum(v1) AS s0, count(DISTINCT v0) AS d0 FROM t_w9a GROUP BY id % 16000') AS parity_ok
FROM (
    SELECT w9a_explain('SELECT id % 16000 AS k, count(*) AS c0, sum(v1) AS s0, count(DISTINCT v0) AS d0 FROM t_w9a GROUP BY id % 16000') AS pl
) s;
RESET work_mem;

-- T4-14: Descending integer inputs retain Tier 2 bitmap representation (zero promotion to Tier 3 SiftDu64G).
SET max_parallel_workers_per_gather = 0;
CREATE TABLE t_w9a_desc (g int, v int) WITH (autovacuum_enabled = false);
INSERT INTO t_w9a_desc
SELECT i % 16, 10000 - (i / 16)
FROM generate_series(0, 16 * 600 - 1) i;
CREATE INDEX t_w9a_desc_col ON t_w9a_desc USING sift_col (g, v);
VACUUM (FREEZE, ANALYZE) t_w9a_desc;

SELECT (w9a_du_stats()).accepted >= 0 AS stats_reset;
SELECT count(*) = 16 AS groups_ok FROM (SELECT g, count(DISTINCT v) AS d0 FROM t_w9a_desc GROUP BY g) s;
SELECT accepted = 0 AS stayed_in_bitmap FROM w9a_du_stats();
SELECT w9a_parity('SELECT g, count(DISTINCT v) AS d0 FROM t_w9a_desc GROUP BY g') AS desc_parity_ok;

-- T4-15: Radix distinct conversion (single-hash transition) parity.
SET sift.test_limits = 'f2_granule_rows=2048,dist_pair_radix=256';
SELECT (w9a_du_stats()).converted >= 0 AS stats_reset;
SELECT count(*) = 40 AS groups_ok FROM (SELECT g0, count(DISTINCT v2) AS d0 FROM t_w9a GROUP BY g0) s;
SELECT converted > 0 AS radix_converted FROM w9a_du_stats();
SELECT w9a_parity('SELECT g0, count(DISTINCT v2) AS d0 FROM t_w9a GROUP BY g0') AS radix_parity_ok;
SET sift.test_limits = 'f2_granule_rows=2048';

-- T4-16: Generic distinct single-probe insertion parity (float8, numeric, text, composite row, tight work_mem spill).
SELECT
    w9a_parity('SELECT g0, count(DISTINCT fl) AS d0, count(DISTINCT nm) AS d1, count(DISTINCT tx) AS d2 FROM t_w9a GROUP BY g0') AS generic_mem_ok,
    w9a_parity('SELECT g1, count(DISTINCT (v0, tx)) AS d0 FROM t_w9a GROUP BY g1') AS generic_row_ok;

SET work_mem = '64kB';
SELECT
    w9a_parity('SELECT g0, count(DISTINCT fl) AS d0, count(DISTINCT nm) AS d1, count(DISTINCT tx) AS d2 FROM t_w9a GROUP BY g0') AS generic_spill_ok;
RESET work_mem;

DROP FUNCTION w9a_explain(text), w9a_parity(text), w9a_du_stats();
DROP TABLE t_w9a_desc, t_w9a;
