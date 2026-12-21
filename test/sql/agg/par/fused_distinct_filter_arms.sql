-- Parallel Sift Aggregate keeps fused COUNT(DISTINCT) across FILTER arms on the
-- same column, exporting one record per (group, value) with the OR'd arm mask.

LOAD 'pg_sift';
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET jit = off;
SET max_parallel_maintenance_workers = 0;

DROP TABLE IF EXISTS facts CASCADE;

CREATE TABLE facts (
    id int PRIMARY KEY,
    flag int,
    dist_i int,
    val int
);

INSERT INTO facts
SELECT g,
       CASE WHEN g % 500 = 0 THEN NULL ELSE g % 10 END,
       CASE WHEN g % 200 = 0 THEN NULL ELSE (g % 150000) + 1 END,
       g % 100
FROM generate_series(1, 200000) g; -- 200k rows exceed the parallel scan threshold for fused COUNT(DISTINCT) FILTER arms

-- Add a group where no FILTER arm passes.
INSERT INTO facts VALUES (200001, 99, 1, 0), (200002, 99, 2, 0);

SET client_min_messages = warning;
CREATE INDEX facts_col ON facts USING sift_col (id, flag, dist_i, val);
RESET client_min_messages;
ANALYZE facts;

DO $$
DECLARE
    q text := $q$
        SELECT flag,
               count(DISTINCT dist_i) AS d_all,
               count(DISTINCT dist_i) FILTER (WHERE val >= 20) AS d1,
               count(DISTINCT dist_i) FILTER (WHERE val >= 40) AS d2,
               count(DISTINCT dist_i) FILTER (WHERE val >= 60) AS d3,
               count(DISTINCT dist_i) FILTER (WHERE val < 20)  AS d4
        FROM facts
        GROUP BY flag
    $q$;
    q_no_pass text := $q$
        SELECT flag,
               count(DISTINCT dist_i) FILTER (WHERE val >= 50) AS d_hi,
               count(DISTINCT dist_i) FILTER (WHERE val >= 80) AS d_vhi
        FROM facts
        WHERE flag = 99 OR flag = 0 OR flag IS NULL
        GROUP BY flag
    $q$;
    p_par text := '';
    par_recs int;
    diff_cnt int;
    rec record;
BEGIN
    SET LOCAL work_mem = '4MB';
    SET LOCAL parallel_setup_cost = 0;
    SET LOCAL parallel_tuple_cost = 0;
    SET LOCAL min_parallel_table_scan_size = 0;
    SET LOCAL min_parallel_index_scan_size = 0;

    -- 1. Parity at par=4 vs sift off (overlapping/non-overlapping arms, NULLs).
    SET LOCAL max_parallel_workers_per_gather = 0;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE ref_res ON COMMIT DROP AS ' || q;
    EXECUTE 'CREATE TEMP TABLE ref_np ON COMMIT DROP AS ' || q_no_pass;

    SET LOCAL max_parallel_workers_per_gather = 4;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE sift_res ON COMMIT DROP AS ' || q;
    EXECUTE 'CREATE TEMP TABLE sift_np ON COMMIT DROP AS ' || q_no_pass;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT to_jsonb(t1)::text FROM ref_res t1 EXCEPT ALL SELECT to_jsonb(t2)::text FROM sift_res t2)
        UNION ALL
        (SELECT to_jsonb(t2)::text FROM sift_res t2 EXCEPT ALL SELECT to_jsonb(t1)::text FROM ref_res t1)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'fused_distinct_filter_arms: parity mismatch (diff=%)', diff_cnt;
    END IF;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT to_jsonb(t1)::text FROM ref_np t1 EXCEPT ALL SELECT to_jsonb(t2)::text FROM sift_np t2)
        UNION ALL
        (SELECT to_jsonb(t2)::text FROM sift_np t2 EXCEPT ALL SELECT to_jsonb(t1)::text FROM ref_np t1)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'fused_distinct_filter_arms: no-pass parity mismatch (diff=%)', diff_cnt;
    END IF;

    -- 2. Fused export emits ~1 record per input row, not N_ARMS * rows.
    FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) ' || q LOOP
        p_par := p_par || rec."QUERY PLAN" || E'\n';
    END LOOP;

    par_recs := COALESCE((regexp_match(p_par, '([0-9]+) partial records merged'))[1]::int, 0);
    IF par_recs = 0 THEN
        RAISE EXCEPTION 'fused_distinct_filter_arms: expected parallel partial records:%', E'\n' || p_par;
    END IF;
    IF par_recs > 300000 THEN
        RAISE EXCEPTION 'fused_distinct_filter_arms: too many partial records (%)', par_recs;
    END IF;

    RAISE NOTICE 'fused_distinct_filter_arms: OK';
END $$;

DROP TABLE facts;
DROP EXTENSION pg_sift;
