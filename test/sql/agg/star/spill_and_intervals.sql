-- Star join multi-dim spill, single-stream chunking, 20-interval period pruning, and work_mem-scaled SSP_EXACT.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET seq_page_cost = 40;
\ir test/common/sql/agg/base.sql

-- 1. Multi-dim star spill under tight work_mem + single-stream chunking (H4)
CREATE TABLE sf_fact (k1 int NOT NULL, k2 int NOT NULL, val int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO sf_fact SELECT (g % 140) + 1, (g % 140) + 1, g % 19 FROM generate_series(1, 2800) g;
CREATE INDEX sf_fact_idx ON sf_fact USING sift_col (k1, k2, val);

CREATE TABLE sf_d1 (k1 int NOT NULL, grp int NOT NULL, lbl text NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE sf_d2 (k2 int NOT NULL, grp int NOT NULL, lbl text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO sf_d1 SELECT g, g % 5, 'a' || g || '_' || repeat('x', 150) FROM generate_series(1, 140) g;
INSERT INTO sf_d2 SELECT g, g % 5, 'b' || g || '_' || repeat('y', 150) FROM generate_series(1, 140) g;

-- Small dim (~2kB) + medium dim (~20kB): exceeds 16kB equal split, fits in 30kB dynamic remaining budget
CREATE TABLE sf_tiny (k1 int NOT NULL, tag int NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE sf_med (k2 int NOT NULL, lbl text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO sf_tiny SELECT g, g % 5 FROM generate_series(1, 20) g;
INSERT INTO sf_med SELECT g, 'm' || g || '_' || repeat('z', 140) FROM generate_series(1, 70) g;

-- Skewed single-key dim to exercise chunk streaming (cannot split by hash parts).
CREATE TABLE sf_skew (k1 int NOT NULL, grp int NOT NULL, lbl text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO sf_skew SELECT 1, g % 7, 's' || g || '_' || repeat('w', 220) FROM generate_series(1, 600) g;

VACUUM (FREEZE, ANALYZE) sf_fact, sf_d1, sf_d2, sf_tiny, sf_med, sf_skew;

-- Initialize pg_temp before preparing so temp tables in sf_run_prepared do not invalidate cached plans.
CREATE TEMP TABLE sf_init_tmp (x int);
DROP TABLE sf_init_tmp;

-- Prepare star plans under 4MB work_mem, then execute under 64kB work_mem to force runtime spill.
SET work_mem = '4MB';
SET sift.agg_force = on;
SET plan_cache_mode = force_generic_plan;

PREPARE p_multi_inner(int) AS
SELECT d1.grp AS g1, d2.grp AS g2, count(*) AS n, min(d1.lbl) AS l1, min(d2.lbl) AS l2, sum(f.val) AS s
FROM sf_fact f
JOIN sf_d1 d1 ON d1.k1 = f.k1
JOIN sf_d2 d2 ON d2.k2 = f.k2
WHERE f.val >= $1
GROUP BY d1.grp, d2.grp;

PREPARE p_multi_left(int) AS
SELECT d1.grp AS g1, d2.grp AS g2, count(*) AS n, min(d1.lbl) AS l1, min(d2.lbl) AS l2, sum(f.val) AS s
FROM sf_fact f
LEFT JOIN sf_d1 d1 ON d1.k1 = f.k1
LEFT JOIN sf_d2 d2 ON d2.k2 = f.k2
WHERE f.val >= $1
GROUP BY d1.grp, d2.grp;

PREPARE p_dyn_budget(int) AS
SELECT d1.tag, count(*) AS n, min(d2.lbl) AS l2, sum(f.val) AS s
FROM sf_fact f
JOIN sf_tiny d1 ON d1.k1 = f.k1
JOIN sf_med d2 ON d2.k2 = f.k2
WHERE f.val >= $1
GROUP BY d1.tag;

PREPARE p_skew_inner(int) AS
SELECT s.grp, count(*) AS n, min(s.lbl) AS ls, sum(f.val) AS sv
FROM sf_fact f
JOIN sf_skew s ON s.k1 = f.k1
WHERE f.val >= $1
GROUP BY s.grp;

PREPARE p_skew_left(int) AS
SELECT s.grp, count(*) AS n, min(s.lbl) AS ls, sum(f.val) AS sv
FROM sf_fact f
LEFT JOIN sf_skew s ON s.k1 = f.k1
WHERE f.val >= $1
GROUP BY s.grp;

-- Warm generic plans at 4MB work_mem so CustomScan(Sift Aggregate) plans are cached.
DO $$
DECLARE p text; r text;
BEGIN
    FOREACH p IN ARRAY ARRAY['p_multi_inner', 'p_multi_left', 'p_dyn_budget', 'p_skew_inner', 'p_skew_left'] LOOP
        EXECUTE format('EXPLAIN (COSTS OFF) EXECUTE %I(0)', p) INTO r;
    END LOOP;
END $$;

CREATE FUNCTION sf_run_prepared(
    pname text,
    dst text,
    OUT pushed bool,
    OUT max_child_loops int
) LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
BEGIN
    EXECUTE format('EXPLAIN (ANALYZE, FORMAT JSON) EXECUTE %I(0)', pname) INTO j;
    pushed := jsonb_path_exists(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    max_child_loops := coalesce((SELECT max(x::int) FROM jsonb_path_query(j, '$.** ? (@."Node Type" == "Seq Scan")."Actual Loops"') x), 0);
    EXECUTE format('CREATE TEMP TABLE %I AS EXECUTE %I(0)', dst, pname);
END $$;

CREATE FUNCTION sf_diff_ref(dst text, ref_sql text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
    diff bigint;
BEGIN
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE sf_want AS ' || ref_sql;
    EXECUTE format('SELECT count(*) FROM ((TABLE %I EXCEPT ALL TABLE sf_want) UNION ALL (TABLE sf_want EXCEPT ALL TABLE %I)) d', dst, dst) INTO diff;
    EXECUTE format('DROP TABLE %I, sf_want', dst);
    RETURN diff = 0;
END $$;

SET work_mem = '64kB';
SET hash_mem_multiplier = 1;

-- Run all prepared statements under tight work_mem BEFORE toggling sift.enable_agg (which invalidates cached plans).
SELECT 'multi_dim_inner' AS c, r.pushed FROM sf_run_prepared('p_multi_inner', 'sf_res_mi') r;
SELECT 'multi_dim_left' AS c, r.pushed FROM sf_run_prepared('p_multi_left', 'sf_res_ml') r;
SELECT 'dynamic_budget_share' AS c, r.pushed, r.max_child_loops <= 1 AS no_rescan FROM sf_run_prepared('p_dyn_budget', 'sf_res_db') r;
SELECT 'skew_inner_chunks' AS c, r.pushed, r.max_child_loops <= 2 AS single_stream FROM sf_run_prepared('p_skew_inner', 'sf_res_si') r;
SELECT 'skew_left_chunks' AS c, r.pushed, r.max_child_loops <= 3 AS single_stream_plus_keys FROM sf_run_prepared('p_skew_left', 'sf_res_sl') r;

-- Exact parity against sift.enable_agg = off for every H4 case
SELECT 'parity_multi_dim_inner' AS c, sf_diff_ref('sf_res_mi', 'SELECT d1.grp AS g1, d2.grp AS g2, count(*) AS n, min(d1.lbl) AS l1, min(d2.lbl) AS l2, sum(f.val) AS s FROM sf_fact f JOIN sf_d1 d1 ON d1.k1 = f.k1 JOIN sf_d2 d2 ON d2.k2 = f.k2 WHERE f.val >= 0 GROUP BY d1.grp, d2.grp') AS parity;
SELECT 'parity_multi_dim_left' AS c, sf_diff_ref('sf_res_ml', 'SELECT d1.grp AS g1, d2.grp AS g2, count(*) AS n, min(d1.lbl) AS l1, min(d2.lbl) AS l2, sum(f.val) AS s FROM sf_fact f LEFT JOIN sf_d1 d1 ON d1.k1 = f.k1 LEFT JOIN sf_d2 d2 ON d2.k2 = f.k2 WHERE f.val >= 0 GROUP BY d1.grp, d2.grp') AS parity;
SELECT 'parity_dynamic_budget' AS c, sf_diff_ref('sf_res_db', 'SELECT d1.tag, count(*) AS n, min(d2.lbl) AS l2, sum(f.val) AS s FROM sf_fact f JOIN sf_tiny d1 ON d1.k1 = f.k1 JOIN sf_med d2 ON d2.k2 = f.k2 WHERE f.val >= 0 GROUP BY d1.tag') AS parity;
SELECT 'parity_skew_inner' AS c, sf_diff_ref('sf_res_si', 'SELECT s.grp, count(*) AS n, min(s.lbl) AS ls, sum(f.val) AS sv FROM sf_fact f JOIN sf_skew s ON s.k1 = f.k1 WHERE f.val >= 0 GROUP BY s.grp') AS parity;
SELECT 'parity_skew_left' AS c, sf_diff_ref('sf_res_sl', 'SELECT s.grp, count(*) AS n, min(s.lbl) AS ls, sum(f.val) AS sv FROM sf_fact f LEFT JOIN sf_skew s ON s.k1 = f.k1 WHERE f.val >= 0 GROUP BY s.grp') AS parity;

DEALLOCATE p_multi_inner;
DEALLOCATE p_multi_left;
DEALLOCATE p_dyn_budget;
DEALLOCATE p_skew_inner;
DEALLOCATE p_skew_left;
RESET plan_cache_mode;
RESET sift.agg_force;
RESET hash_mem_multiplier;
RESET work_mem;

-- 2. 20-interval period join pruning + work_mem-scaled SSP_EXACT (T4-11)
CREATE TABLE si_fact (k int NOT NULL, v int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO si_fact SELECT g, g % 13 FROM generate_series(1, 49152) g;
CREATE INDEX si_fact_idx ON si_fact USING sift_col (k, v);
VACUUM (FREEZE, ANALYZE) si_fact;

CREATE FUNCTION si_check(
    q text,
    OUT pushed bool,
    OUT scanned int,
    OUT pruned int,
    OUT parity bool
) LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    pushed := jsonb_path_exists(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    scanned := coalesce((SELECT sum(x::int) FROM jsonb_path_query(j, '$.**."Granules"."Scanned"') x), 0);
    pruned := coalesce((SELECT sum(x::int) FROM jsonb_path_query(j, '$.**."Granules"."Pruned By Zone Map"') x), 0);
    parity := outcome(q, true) = outcome(q, false);
END $$;

-- 2a. 20 disjoint intervals in granules 1 and 4 only (2 empty middle gap granules 2..3 + outer 0, 5 pruned)
SELECT 'period_20_intervals' AS c, c.pushed, c.scanned = 2 AS only_two_grans, c.pruned >= 4 AS pruned_gaps_and_outer, c.parity
FROM (
    SELECT string_agg(format('(%L::int4range)', r), ', ') AS vals
    FROM (
        SELECT int4range(9000 + i * 100, 9010 + i * 100, '[]') AS r FROM generate_series(0, 9) i
        UNION ALL
        SELECT int4range(34000 + i * 100, 34010 + i * 100, '[]') AS r FROM generate_series(0, 9) i
    ) s
) v,
LATERAL si_check('SELECT v, count(*), sum(k) FROM si_fact f JOIN (VALUES ' || v.vals || ') p(r) ON f.k <@ p.r GROUP BY v') c;

-- 2b. 1500 distinct integer keys (> 1024) in granules 1 and 4: work_mem-scaled SSP_EXACT prunes middle gaps
CREATE TABLE si_dim (k int NOT NULL, grp int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO si_dim
SELECT 9000 + i * 2, i % 5 FROM generate_series(0, 749) i
UNION ALL
SELECT 34000 + i * 2, i % 5 FROM generate_series(0, 749) i;
VACUUM (FREEZE, ANALYZE) si_dim;

SELECT 'exact_1500_keys' AS c, c.pushed, c.scanned <= 2 AS pruned_middle_gaps, c.parity
FROM si_check('SELECT d.grp, count(*), sum(f.v) FROM si_fact f JOIN si_dim d ON f.k = d.k GROUP BY d.grp') c;

RESET seq_page_cost;
DROP FUNCTION sf_run_prepared(text, text), sf_diff_ref(text, text), si_check(text);
DROP FUNCTION runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text);
DROP TABLE sf_fact, sf_d1, sf_d2, sf_tiny, sf_med, sf_skew, si_fact, si_dim;
DROP EXTENSION pg_sift;
