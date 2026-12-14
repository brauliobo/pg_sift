-- Wave 9 Track 4A: fused grouped accumulation over shared GIDs (T4-5), granule-level
-- dictionary-coded grouped distinct (T4-7), composite dict+int grouping key cache (T4-8),
-- and native bitmask filter evaluation without eager transpose (T4-9).
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=2048';
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION w9b_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    diff_cnt bigint;
    old_agg text := current_setting('sift.enable_agg');
BEGIN
    EXECUTE 'CREATE TEMP TABLE _w9b_on AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _w9b_off AS ' || q;
    PERFORM set_config('sift.enable_agg', old_agg, true);
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM _w9b_on EXCEPT ALL SELECT * FROM _w9b_off)
        UNION ALL
        (SELECT * FROM _w9b_off EXCEPT ALL SELECT * FROM _w9b_on)
    ) d;
    DROP TABLE _w9b_on, _w9b_off;
    RETURN diff_cnt = 0;
END $$;

CREATE FUNCTION w9b_uses_sift(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
BEGIN
    EXECUTE 'EXPLAIN (COSTS OFF, FORMAT JSON) ' || q INTO j;
    RETURN j::text ~ 'Sift Aggregate';
END $$;

CREATE TABLE t_w9b (
    id  int,
    g0  int,
    g1  int,
    d0  text,
    d1  text,
    s0  text,
    x0  int,
    x1  bigint,
    f0  float8,
    fl  int
) WITH (autovacuum_enabled = false);

INSERT INTO t_w9b
SELECT
    i,
    i % 30,
    CASE WHEN i % 19 = 0 THEN NULL ELSE i % 11 END,
    CASE WHEN i % 23 = 0 THEN NULL ELSE 'cat_' || lpad((i % 25)::text, 3, '0') END,
    CASE WHEN i % 31 = 0 THEN NULL ELSE 'sub_' || lpad((i % 13)::text, 3, '0') END,
    CASE WHEN i % 29 = 0 THEN NULL ELSE repeat('p', 48) || '_' || ((i * 7) % 40)::text END,
    CASE WHEN i % 13 = 0 THEN NULL ELSE (i * 17) % 1000 - 500 END,
    CASE WHEN i % 17 = 0 THEN NULL ELSE (i * 31)::bigint % 50000 END,
    CASE WHEN i % 11 = 0 THEN NULL ELSE ((i * 23) % 700)::float8 / 7.0 END,
    i % 100
FROM generate_series(1, 24000) i;

CREATE INDEX t_w9b_col ON t_w9b USING sift_col (id, g0, g1, d0, d1, s0, x0, x1, f0, fl);
VACUUM (FREEZE, ANALYZE) t_w9b;

-- T4-5: Multi-aggregate GROUP BY with shared GIDs, NULLs, compact path, and sparse filters.
SELECT
    w9b_uses_sift('SELECT g0, count(*) AS c0, count(x0) AS c1, sum(x0) AS s0, avg(x0) AS a0, min(x0) AS mn0, max(x0) AS mx0, sum(x1) AS s1, min(f0) AS mn1, max(f0) AS mx1 FROM t_w9b GROUP BY g0') AS compact_sift,
    w9b_parity('SELECT g0, count(*) AS c0, count(x0) AS c1, sum(x0) AS s0, avg(x0) AS a0, min(x0) AS mn0, max(x0) AS mx0, sum(x1) AS s1, min(f0) AS mn1, max(f0) AS mx1 FROM t_w9b GROUP BY g0') AS compact_parity;

SELECT
    w9b_uses_sift('SELECT g0, count(*) AS c0, count(x0) AS c1, sum(x0) AS s0, min(x0) AS mn0, max(x0) AS mx0, count(*) FILTER (WHERE fl < 2) AS c2, sum(x0) FILTER (WHERE fl < 2) AS s1, min(x1) FILTER (WHERE fl = 0) AS mn1, max(x1) FILTER (WHERE fl = 0) AS mx1, sum(x1) FILTER (WHERE fl >= 50) AS s2 FROM t_w9b GROUP BY g0') AS filtered_sift,
    w9b_parity('SELECT g0, count(*) AS c0, count(x0) AS c1, sum(x0) AS s0, min(x0) AS mn0, max(x0) AS mx0, count(*) FILTER (WHERE fl < 2) AS c2, sum(x0) FILTER (WHERE fl < 2) AS s1, min(x1) FILTER (WHERE fl = 0) AS mn1, max(x1) FILTER (WHERE fl = 0) AS mx1, sum(x1) FILTER (WHERE fl >= 50) AS s2 FROM t_w9b GROUP BY g0') AS filtered_parity;

-- T4-7: Dictionary-coded repeated long-string COUNT(DISTINCT) grouped by integer key (with NULLs and filters).
SELECT
    w9b_uses_sift('SELECT g0, count(DISTINCT s0) AS d0, count(DISTINCT s0) FILTER (WHERE fl < 40) AS d1 FROM t_w9b GROUP BY g0') AS dict_dist_sift,
    w9b_parity('SELECT g0, count(DISTINCT s0) AS d0, count(DISTINCT s0) FILTER (WHERE fl < 40) AS d1 FROM t_w9b GROUP BY g0') AS dict_dist_parity;

-- T4-8: Composite grouping keys with dictionary-coded text + integer columns (plus NULLs, filters, GROUPING SETS).
SELECT
    w9b_uses_sift('SELECT d0, g1, count(*) AS c0, sum(x0) AS s0, sum(x1) FILTER (WHERE fl < 30) AS s1 FROM t_w9b GROUP BY d0, g1') AS comp_di_sift,
    w9b_parity('SELECT d0, g1, count(*) AS c0, sum(x0) AS s0, sum(x1) FILTER (WHERE fl < 30) AS s1 FROM t_w9b GROUP BY d0, g1') AS comp_di_parity,
    w9b_parity('SELECT g1, d0, count(*) AS c0, min(x0) AS mn0, max(x0) AS mx0 FROM t_w9b GROUP BY g1, d0') AS comp_id_parity,
    w9b_parity('SELECT d0, d1, g0, count(*) AS c0, sum(x1) AS s0 FROM t_w9b GROUP BY d0, d1, g0') AS comp_ddi_parity,
    w9b_parity('SELECT d0, g1, count(*) AS c0, sum(x0) AS s0 FROM t_w9b GROUP BY GROUPING SETS ((d0, g1), (d0), ())') AS comp_gsets_parity;

-- T4-9: Multiple FILTER (WHERE ...) clauses (IS NULL, IS NOT NULL, range, equality, IN, sparse & dense).
SELECT
    w9b_uses_sift('SELECT count(*) FILTER (WHERE x0 IS NULL) AS c0, count(*) FILTER (WHERE x0 IS NOT NULL) AS c1, sum(x1) FILTER (WHERE fl < 5) AS s0, sum(x1) FILTER (WHERE fl >= 5 AND fl < 25) AS s1, count(x0) FILTER (WHERE fl IN (1, 2, 3)) AS c2, min(x1) FILTER (WHERE fl >= 95) AS mn0, max(x1) FILTER (WHERE fl >= 95) AS mx0 FROM t_w9b') AS f_plain_sift,
    w9b_parity('SELECT count(*) FILTER (WHERE x0 IS NULL) AS c0, count(*) FILTER (WHERE x0 IS NOT NULL) AS c1, sum(x1) FILTER (WHERE fl < 5) AS s0, sum(x1) FILTER (WHERE fl >= 5 AND fl < 25) AS s1, count(x0) FILTER (WHERE fl IN (1, 2, 3)) AS c2, min(x1) FILTER (WHERE fl >= 95) AS mn0, max(x1) FILTER (WHERE fl >= 95) AS mx0 FROM t_w9b') AS f_plain_parity,
    w9b_uses_sift('SELECT g0, count(*) FILTER (WHERE fl < 5) AS c0, sum(x1) FILTER (WHERE fl >= 5 AND fl < 25) AS s1, count(x0) FILTER (WHERE fl IN (1, 2, 3)) AS c2, min(x1) FILTER (WHERE fl >= 95) AS mn0, max(x1) FILTER (WHERE fl >= 95) AS mx0 FROM t_w9b GROUP BY g0') AS f_group_sift,
    w9b_parity('SELECT g0, count(*) FILTER (WHERE x0 IS NULL) AS c0, count(*) FILTER (WHERE x0 IS NOT NULL) AS c1, sum(x1) FILTER (WHERE fl < 5) AS s0, sum(x1) FILTER (WHERE fl >= 5 AND fl < 25) AS s1, count(x0) FILTER (WHERE fl IN (1, 2, 3)) AS c2, min(x1) FILTER (WHERE fl >= 95) AS mn0, max(x1) FILTER (WHERE fl >= 95) AS mx0 FROM t_w9b GROUP BY g0') AS f_group_parity;

DROP FUNCTION w9b_uses_sift(text), w9b_parity(text);
DROP TABLE t_w9b;
