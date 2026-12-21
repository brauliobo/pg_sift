-- Parallel radix spill reads each partition sequentially (temp read/written ~1x)
-- and bounds radix_nparts by the budget so small queries do not spill.
LOAD 'pg_sift';
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET jit = off;
SET max_parallel_maintenance_workers = 0;

DROP TABLE IF EXISTS facts CASCADE;

CREATE TABLE facts (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    val int NOT NULL
);

INSERT INTO facts
SELECT g, (g % 100000) + 1, (g % 100)
FROM generate_series(1, 200000) g; -- 200k rows force parallel radix spill so sequential temp read/write ratio is measurable

SET client_min_messages = warning;
CREATE INDEX facts_col ON facts USING sift_col (id, k1, val);
RESET client_min_messages;
ANALYZE facts;

DO $$
DECLARE
    q_big text := 'SELECT k1, count(*) AS c, sum(val) AS s FROM facts GROUP BY k1';
    q_small text := 'SELECT k1 % 100 AS k, count(*) AS c, sum(val) AS s FROM facts GROUP BY 1';
    p_big text := '';
    p_small text := '';
    big_tr int;
    big_tw int;
    small_tw int;
    diff_cnt int;
    rec record;
BEGIN
    IF current_setting('server_version_num')::int < 180000 THEN
        RAISE NOTICE 'radix_spill_sequential_reads: skipped below pg18';
        RETURN;
    END IF;

    SET LOCAL work_mem = '4MB';
    SET LOCAL max_parallel_workers_per_gather = 4;
    SET LOCAL parallel_setup_cost = 0;
    SET LOCAL parallel_tuple_cost = 0;
    SET LOCAL min_parallel_table_scan_size = 0;
    SET LOCAL min_parallel_index_scan_size = 0;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE ref_res ON COMMIT DROP AS ' || q_big;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE sift_res ON COMMIT DROP AS ' || q_big;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT to_jsonb(t1)::text FROM ref_res t1 EXCEPT ALL SELECT to_jsonb(t2)::text FROM sift_res t2)
        UNION ALL
        (SELECT to_jsonb(t2)::text FROM sift_res t2 EXCEPT ALL SELECT to_jsonb(t1)::text FROM ref_res t1)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'radix_spill_sequential_reads: parity mismatch (diff=%)', diff_cnt;
    END IF;

    FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) ' || q_big LOOP
        p_big := p_big || rec."QUERY PLAN" || E'\n';
    END LOOP;
    IF p_big !~ 'Parallel Custom Scan \(Sift Aggregate\)' THEN
        RAISE EXCEPTION 'radix_spill_sequential_reads: expected parallel Sift Aggregate:%', E'\n' || p_big;
    END IF;

    big_tr := COALESCE((regexp_match(p_big, 'temp read=([0-9]+) written=[0-9]+'))[1]::int, 0);
    big_tw := COALESCE((regexp_match(p_big, 'temp read=[0-9]+ written=([0-9]+)'))[1]::int, 0);
    IF big_tw > 0 AND big_tr > big_tw * 2 THEN
        RAISE EXCEPTION 'radix_spill_sequential_reads: temp read=% written=% (expected <= 2x)', big_tr, big_tw;
    END IF;

    FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) ' || q_small LOOP
        p_small := p_small || rec."QUERY PLAN" || E'\n';
    END LOOP;
    small_tw := COALESCE((regexp_match(p_small, 'temp read=[0-9]+ written=([0-9]+)'))[1]::int, 0);
    IF small_tw > 0 THEN
        RAISE EXCEPTION 'radix_spill_sequential_reads: small query spilled % temp blocks', small_tw;
    END IF;

    RAISE NOTICE 'radix_spill_sequential_reads: ok';
END $$;

DROP TABLE facts;
DROP EXTENSION pg_sift;
