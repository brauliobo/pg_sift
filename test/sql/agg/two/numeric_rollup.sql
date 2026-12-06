-- Sift Two-Level Aggregate with NUMERICOID inputs and outputs: avg(int2/int4/int8/numeric),
-- sum(int8), stddev/variance, NaN/Infinity/-Infinity, scale and -0.0 parity, NULLs, empty sets,
-- FILTER, HAVING, DISTINCT, ROLLUP, UNION ALL, spine joins, spill, parallel workers, and raising
-- expressions on both sift_col and sift_table.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SET enable_seqscan = off;
SET sift.agg_force = on;

CREATE TABLE tn_col (
    id int PRIMARY KEY,
    grp int,
    knum numeric,
    v2 int2,
    v4 int4,
    v8 int8,
    vn numeric,
    vns numeric(12, 2),
    txt text
) WITH (autovacuum_enabled = false);
INSERT INTO tn_col
SELECT i,
       i % 200,
       (i % 40)::numeric + CASE WHEN i % 3 = 0 THEN 0.0 ELSE 0.00 END,
       (i % 100)::int2,
       (i % 1000)::int4,
       (i::int8 * 1000000000),
       ((i % 50) * 0.125)::numeric,
       ((i % 50) * 0.25)::numeric(12, 2),
       CASE WHEN i % 10 = 0 THEN 'bad' ELSE (i % 50)::text END
FROM generate_series(1, 2000) i;
CREATE INDEX tn_col_ix ON tn_col USING sift_col (id, grp, knum, v2, v4, v8, vn, vns, txt);
VACUUM (FREEZE, ANALYZE) tn_col;

CREATE TABLE tn_tbl (
    id int PRIMARY KEY,
    grp int,
    knum numeric,
    v2 int2,
    v4 int4,
    v8 int8,
    vn numeric,
    vns numeric(12, 2)
) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO tn_tbl SELECT id, grp, knum, v2, v4, v8, vn, vns FROM tn_col;
VACUUM (FREEZE, ANALYZE) tn_tbl;

CREATE TABLE tn_edge (
    id int PRIMARY KEY,
    grp int,
    knum numeric,
    v4 int4,
    v8 int8,
    vn numeric,
    vns numeric(12, 2)
) WITH (autovacuum_enabled = false);
INSERT INTO tn_edge VALUES
    (1, 1, 1.0, 100, 1000000000000, 1.00, 1.25),
    (2, 1, 1.00, 200, 2000000000000, 2.5, 2.50),
    (3, 1, -0.00, NULL, NULL, NULL, NULL),
    (4, 2, 0.0, NULL, NULL, NULL, NULL),
    (5, 2, NULL, 50, 500000000000, -0.0, 0.00),
    (6, 3, 'NaN'::numeric, 1, 1, 'NaN'::numeric, 1.00),
    (7, 3, 'Infinity'::numeric, 2, 2, 'Infinity'::numeric, 2.00),
    (8, 3, '-Infinity'::numeric, 3, 3, '-Infinity'::numeric, 3.00),
    (9, 4, 2.0, 4, 4, 12345678901234567890123456789012345678901234567890.12345678901234567890, 9.99),
    (10, 4, 2.00, 6, 6, 98765432109876543210987654321098765432109876543210.87654321098765432109, 0.01);
CREATE INDEX tn_edge_ix ON tn_edge USING sift_col (id, grp, knum, v4, v8, vn, vns);
VACUUM (FREEZE, ANALYZE) tn_edge;

CREATE TABLE tn_sp (grp int, knum numeric, sp_val numeric);
INSERT INTO tn_sp SELECT g, (g % 40)::numeric, (g * 0.5)::numeric FROM generate_series(0, 220) g;
VACUUM (FREEZE, ANALYZE) tn_sp;

CREATE FUNCTION pg_temp.tn_two(q text, use_seqscan bool DEFAULT false) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    SET LOCAL sift.enable_agg = on;
    IF use_seqscan THEN SET LOCAL enable_seqscan = on; ELSE SET LOCAL enable_seqscan = off; END IF;
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
    RETURN EXISTS (SELECT FROM jsonb_path_query(j, 'strict $.**."Custom Plan Provider"') p WHERE p #>> '{}' = 'Sift Two-Level Aggregate');
END $$;

CREATE FUNCTION pg_temp.tn_same(q text, use_seqscan bool DEFAULT false) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a jsonb; b jsonb;
BEGIN
    SET LOCAL sift.enable_agg = on;
    IF use_seqscan THEN SET LOCAL enable_seqscan = on; ELSE SET LOCAL enable_seqscan = off; END IF;
    EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (%s) t', q) INTO a;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL enable_seqscan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (%s) t', q) INTO b;
    RETURN a IS NOT DISTINCT FROM b;
END $$;

CREATE FUNCTION pg_temp.tn_same_sql(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE diff bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'CREATE TEMP TABLE tn_r_on ON COMMIT DROP AS ' || q;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL enable_seqscan = on;
    EXECUTE 'CREATE TEMP TABLE tn_r_off ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO diff FROM ((TABLE tn_r_on EXCEPT ALL TABLE tn_r_off) UNION ALL (TABLE tn_r_off EXCEPT ALL TABLE tn_r_on)) x;
    DROP TABLE tn_r_on, tn_r_off;
    RETURN diff = 0;
END $$;

-- Plan shape check with plain EXPLAIN (COSTS OFF)
EXPLAIN (COSTS OFF)
SELECT grp, avg(a4), sum(s8), min(a8), max(an), count(an), count(DISTINCT an), stddev(a4)
FROM (SELECT id, grp, avg(v4) a4, sum(v8) s8, avg(v8) a8, avg(vn) an FROM tn_col GROUP BY id, grp) s
GROUP BY grp;

-- 1. Core nested rollups across int2/int4/int8/numeric on sift_col and sift_table
SELECT name, pg_temp.tn_two(q, seq) AS two_level, pg_temp.tn_same(q, seq) AS same FROM (VALUES
    ('col_all_aggs',
     'SELECT grp % 10 AS g, avg(a2), sum(a2), min(a2), max(a2), count(a2), count(DISTINCT a2),
             avg(a4), sum(a4), avg(a8), sum(a8), avg(s8), sum(s8), min(s8), max(s8),
             avg(an), sum(an), min(an), max(an), avg(ans), sum(ans),
             stddev(a4), stddev_pop(a8), stddev_samp(an), variance(an), var_pop(s8), var_samp(a2)
      FROM (SELECT id, grp, avg(v2) a2, avg(v4) a4, avg(v8) a8, sum(v8) s8, avg(vn) an, avg(vns) ans FROM tn_col GROUP BY id, grp) s
      GROUP BY grp % 10', false),
    ('table_all_aggs',
     'SELECT grp % 10 AS g, avg(a2), sum(a2), min(a2), max(a2), count(a2), count(DISTINCT a2),
             avg(s8), sum(s8), avg(an), sum(an), avg(ans), sum(ans), stddev(an)
      FROM (SELECT id, grp, avg(v2) a2, sum(v8) s8, avg(vn) an, avg(vns) ans FROM tn_tbl GROUP BY id, grp) s
      GROUP BY grp % 10', true),
    ('distinct_filter_having',
     'SELECT grp % 15 AS g, sum(DISTINCT s8) FILTER (WHERE grp % 3 <> 0), avg(DISTINCT an),
             min(DISTINCT ans), max(DISTINCT ans), count(DISTINCT an)
      FROM (SELECT id, grp, sum(v8) s8, avg(vn) an, avg(vns) ans FROM tn_col GROUP BY id, grp) s
      GROUP BY grp % 15 HAVING count(*) >= 5', false),
    ('union_all_arms',
     'SELECT grp % 10 AS g, avg(an), sum(s8), count(DISTINCT id)
      FROM (SELECT id, grp, avg(vn) an, sum(v8) s8 FROM tn_col GROUP BY id, grp
            UNION ALL
            SELECT id, grp, avg(v4), sum(v8) FROM tn_col GROUP BY id, grp) s
      GROUP BY grp % 10', false),
    ('spine_left_join',
     'SELECT sp.grp % 20 AS g, count(*) AS n, count(m.an) AS nn, avg(m.an), sum(m.s8), sum(sp.sp_val)
      FROM (SELECT grp, sp_val FROM tn_sp WHERE grp * 1 = grp) sp
      LEFT JOIN (SELECT id, grp, avg(vns) an, sum(v8) s8 FROM tn_col GROUP BY id, grp) m ON m.grp = sp.grp
      GROUP BY sp.grp % 20', false),
    ('spine_numeric_key',
     'SELECT sp.knum, avg(m.an), sum(m.s8)
      FROM (SELECT DISTINCT knum FROM tn_sp WHERE knum IS NOT NULL) sp
      JOIN (SELECT id, knum, avg(vns) an, sum(v8) s8 FROM tn_col GROUP BY id, knum) m ON m.knum = sp.knum
      GROUP BY sp.knum', false)
) v(name, q, seq) ORDER BY name;

-- 2. Edge values: NaN, Infinity, -Infinity, -0.0, scale preservation, 100+ digits, all-NULL, empty sets, ROLLUP
SELECT name, pg_temp.tn_two(q) AS two_level, pg_temp.tn_same(q) AS same FROM (VALUES
    ('edge_all_types',
     'SELECT grp, avg(a4), sum(a4), avg(s8), sum(s8), min(s8), max(s8), count(s8),
             avg(an), sum(an), min(an), max(an), count(an), count(DISTINCT an),
             avg(ans), sum(ans), min(ans), max(ans)
      FROM (SELECT id, grp, avg(v4) a4, sum(v8) s8, avg(vn) an, avg(vns) ans FROM tn_edge GROUP BY id, grp) s
      GROUP BY grp'),
    ('edge_inf_nan_combo',
     'SELECT avg(an), sum(an), min(an), max(an), count(an), count(DISTINCT an), stddev(an)
      FROM (SELECT id, avg(vn) an FROM tn_edge WHERE grp = 3 GROUP BY id) s'),
    ('edge_all_null_inner',
     'SELECT grp, avg(an), sum(an), min(an), max(an), count(an), count(*)
      FROM (SELECT id, grp, avg(v4) an FROM tn_edge WHERE id IN (3, 4) GROUP BY id, grp) s
      GROUP BY grp'),
    ('edge_empty_global',
     'SELECT avg(an), sum(an), min(an), max(an), count(an), count(DISTINCT an), count(*), stddev(an)
      FROM (SELECT id, avg(vn) an FROM tn_edge WHERE grp = 999 GROUP BY id) s'),
    ('edge_empty_grouped',
     'SELECT grp, avg(an), sum(an), count(an)
      FROM (SELECT id, grp, avg(vn) an FROM tn_edge WHERE grp = 999 GROUP BY id, grp) s
      GROUP BY grp'),
    ('edge_raising_0rows_and_filter',
     'SELECT grp, avg(1::numeric / (s8 - 0)), avg(txt::numeric) FILTER (WHERE false)
      FROM (SELECT id, grp, sum(v8) s8, min(txt) txt FROM tn_col WHERE grp = 999 GROUP BY id, grp) s
      GROUP BY grp'),
    ('edge_raising_filtered_out',
     'SELECT grp % 10 AS g, avg(txt::numeric) FILTER (WHERE txt <> ''bad''), sum(1 / (an + 1))
      FROM (SELECT id, grp, avg(vn) an, min(txt) txt FROM tn_col GROUP BY id, grp) s
      GROUP BY grp % 10'),
    ('edge_rollup_canonical_key',
     'SELECT grp, (knum * 1)::numeric(12,0) AS kn, avg(an), sum(s8), grouping(grp, (knum * 1)::numeric(12,0))
      FROM (SELECT id, grp, knum, avg(vn) an, sum(v8) s8 FROM tn_edge WHERE grp IN (1, 2, 4) AND knum IS NOT NULL GROUP BY id, grp, knum) s
      GROUP BY ROLLUP(grp, (knum * 1)::numeric(12,0))')
) v(name, q) ORDER BY name;

-- 3. Numeric GROUP BY key with mixed scales (1.0 vs 1.00) and NaN/Inf/-Inf, plus ROLLUP: SQL equality parity
SELECT pg_temp.tn_two('SELECT knum, avg(an), sum(s8), count(*) FROM (SELECT id, knum, avg(vn) an, sum(v8) s8 FROM tn_edge GROUP BY id, knum) q GROUP BY knum ORDER BY knum') AS two_level,
       pg_temp.tn_same_sql('SELECT knum, avg(an), sum(s8), count(*) FROM (SELECT id, knum, avg(vn) an, sum(v8) s8 FROM tn_edge GROUP BY id, knum) q GROUP BY knum ORDER BY knum') AS same,
       pg_temp.tn_two('SELECT grp, knum, avg(an), sum(s8), grouping(grp, knum) FROM (SELECT id, grp, knum, avg(vn) an, sum(v8) s8 FROM tn_edge GROUP BY id, grp, knum) q GROUP BY ROLLUP(grp, knum)') AS rollup_two,
       pg_temp.tn_same_sql('SELECT grp, knum, avg(an), sum(s8), grouping(grp, knum) FROM (SELECT id, grp, knum, avg(vn) an, sum(v8) s8 FROM tn_edge GROUP BY id, grp, knum) q GROUP BY ROLLUP(grp, knum)') AS rollup_same;

-- 4. Spill at work_mem = 64kB on sift_col and sift_table
SET work_mem = '64kB';
SELECT name, pg_temp.tn_two(q, seq) AS two_level, pg_temp.tn_same(q, seq) AS same FROM (VALUES
    ('spill_col',
     'SELECT grp, avg(an), sum(s8), min(an), max(an), count(an), count(DISTINCT an), stddev(an)
      FROM (SELECT id, grp, avg(vns) an, sum(v8) s8 FROM tn_col GROUP BY id, grp) s
      GROUP BY grp', false),
    ('spill_table',
     'SELECT grp, avg(an), sum(s8), min(an), max(an), count(an), count(DISTINCT an), stddev(an)
      FROM (SELECT id, grp, avg(vns) an, sum(v8) s8 FROM tn_tbl GROUP BY id, grp) s
      GROUP BY grp', true),
    ('spill_distinct_freeze',
     'SELECT grp % 50 AS g, sum(DISTINCT an), avg(DISTINCT s8)
      FROM (SELECT id, grp, avg(vns) an, sum(v8) s8 FROM tn_col GROUP BY id, grp) s
      GROUP BY grp % 50', false),
    ('generic_key_distinct_col',
     'SELECT knum, sum(DISTINCT an)
      FROM (SELECT id, knum, avg(vns) an FROM tn_col GROUP BY id, knum) s
      GROUP BY knum HAVING count(*) >= 5', false),
    ('generic_key_distinct_table',
     'SELECT knum, sum(DISTINCT an)
      FROM (SELECT id, knum, avg(vns) an FROM tn_tbl GROUP BY id, knum) s
      GROUP BY knum HAVING count(*) >= 5', true),
    ('generic_key_rollup_col',
     'SELECT knum, avg(an), grouping(knum)
      FROM (SELECT id, knum, avg(vns) an FROM tn_col GROUP BY id, knum) s
      GROUP BY ROLLUP(knum) HAVING count(*) >= 5', false),
    ('generic_key_rollup_table',
     'SELECT knum, avg(an), grouping(knum)
      FROM (SELECT id, knum, avg(vns) an FROM tn_tbl GROUP BY id, knum) s
      GROUP BY ROLLUP(knum) HAVING count(*) >= 5', true),
    ('generic_highcard_distinct_col',
     'SELECT k, sum(DISTINCT an)
      FROM (SELECT id, id::numeric AS k, avg(vns) an FROM tn_col GROUP BY id) s
      GROUP BY k HAVING count(*) >= 1', false),
    ('generic_highcard_rollup_table',
     'SELECT k, avg(an), grouping(k)
      FROM (SELECT id, id::numeric AS k, avg(vns) an FROM tn_tbl GROUP BY id) s
      GROUP BY ROLLUP(k) HAVING count(*) >= 1', true)
) v(name, q, seq) ORDER BY name;
RESET work_mem;

-- Default work_mem still engages Sift Two-Level Aggregate for bounded generic-key queries
SELECT name, pg_temp.tn_two(q, seq) AS two_level, pg_temp.tn_same(q, seq) AS same FROM (VALUES
    ('default_mem_distinct_col',
     'SELECT knum, sum(DISTINCT an)
      FROM (SELECT id, knum, avg(vns) an FROM tn_col GROUP BY id, knum) s
      GROUP BY knum HAVING count(*) >= 5', false),
    ('default_mem_rollup_table',
     'SELECT knum, avg(an), grouping(knum)
      FROM (SELECT id, knum, avg(vns) an FROM tn_tbl GROUP BY id, knum) s
      GROUP BY ROLLUP(knum) HAVING count(*) >= 5', true)
) v(name, q, seq) ORDER BY name;

-- 5. Parallel execution (max_parallel_workers_per_gather = 4) on sift_col and sift_table
SET max_parallel_workers_per_gather = 4;
SELECT name, pg_temp.tn_two(q, seq) AS two_level, pg_temp.tn_same(q, seq) AS same FROM (VALUES
    ('parallel_col',
     'SELECT grp % 20 AS g, avg(an), sum(s8), min(an), max(an), count(an), count(DISTINCT an), stddev(an)
      FROM (SELECT id, grp, avg(vn) an, sum(v8) s8 FROM tn_col GROUP BY id, grp) s
      GROUP BY grp % 20', false),
    ('parallel_table',
     'SELECT grp % 20 AS g, avg(an), sum(s8), min(an), max(an), count(an), count(DISTINCT an), stddev(an)
      FROM (SELECT id, grp, avg(vn) an, sum(v8) s8 FROM tn_tbl GROUP BY id, grp) s
      GROUP BY grp % 20', true)
) v(name, q, seq) ORDER BY name;
RESET max_parallel_workers_per_gather;

-- 6. Raising expressions raise identical SQLSTATE on error
DO $$
DECLARE c1 text; c2 text; d1 text; d2 text;
BEGIN
    SET LOCAL sift.enable_agg = on;
    BEGIN
        PERFORM avg(txt::numeric) FROM (SELECT id, min(txt) txt FROM tn_col GROUP BY id) s;
    EXCEPTION WHEN OTHERS THEN c1 := SQLSTATE;
    END;
    BEGIN
        PERFORM avg(1::numeric / (v2 - 10)) FROM (SELECT id, min(v2) v2 FROM tn_col GROUP BY id) s;
    EXCEPTION WHEN OTHERS THEN d1 := SQLSTATE;
    END;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL enable_seqscan = on;
    BEGIN
        PERFORM avg(txt::numeric) FROM (SELECT id, min(txt) txt FROM tn_col GROUP BY id) s;
    EXCEPTION WHEN OTHERS THEN c2 := SQLSTATE;
    END;
    BEGIN
        PERFORM avg(1::numeric / (v2 - 10)) FROM (SELECT id, min(v2) v2 FROM tn_col GROUP BY id) s;
    EXCEPTION WHEN OTHERS THEN d2 := SQLSTATE;
    END;
    IF c1 IS DISTINCT FROM c2 OR d1 IS DISTINCT FROM d2 OR c1 <> '22P02' OR d1 <> '22012' THEN
        RAISE EXCEPTION 'SQLSTATE mismatch: cast %/% div %/%', c1, c2, d1, d2;
    END IF;
END $$;

DROP TABLE tn_sp, tn_edge, tn_tbl, tn_col;
