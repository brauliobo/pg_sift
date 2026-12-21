-- Parallel radix admission splits budget continuously under small work_mem so
-- workers keep enough local table room and do not thrash partial exports.
LOAD 'pg_sift';
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET jit = off;
SET max_parallel_maintenance_workers = 0;

DROP TABLE IF EXISTS facts CASCADE;

CREATE TABLE facts (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    k2 int NOT NULL,
    val int NOT NULL
);

INSERT INTO facts
SELECT g, (g % 1000) + 1, g % 10, g % 100
FROM generate_series(1, 200000) g; -- 200k rows exceed small work_mem so parallel radix admission splits budget across workers

SET client_min_messages = warning;
CREATE INDEX facts_col ON facts USING sift_col (id, k1, k2, val);
RESET client_min_messages;
ANALYZE facts;

DO $$
DECLARE
    q text := $q$
        SELECT k2, k1 % 1000 AS b, count(*) AS c, sum(val) AS s
        FROM facts
        GROUP BY GROUPING SETS ((k2, k1 % 1000), (k2), ())
    $q$;
    p_p2 text := '';
    p_p4 text := '';
    recs_p2 int;
    recs_p4 int;
    diff_cnt int;
    rec record;
BEGIN
    IF current_setting('server_version_num')::int < 180000 THEN
        RETURN;
    END IF;

    SET LOCAL work_mem = '4MB';
    SET LOCAL parallel_setup_cost = 0;
    SET LOCAL parallel_tuple_cost = 0;
    SET LOCAL min_parallel_table_scan_size = 0;
    SET LOCAL min_parallel_index_scan_size = 0;

    SET LOCAL max_parallel_workers_per_gather = 0;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE ref_res ON COMMIT DROP AS ' || q;

    SET LOCAL max_parallel_workers_per_gather = 4;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE sift_res ON COMMIT DROP AS ' || q;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT to_jsonb(t1)::text FROM ref_res t1 EXCEPT ALL SELECT to_jsonb(t2)::text FROM sift_res t2)
        UNION ALL
        (SELECT to_jsonb(t2)::text FROM sift_res t2 EXCEPT ALL SELECT to_jsonb(t1)::text FROM ref_res t1)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'radix_admit_small_budget: parity mismatch (diff=%)', diff_cnt;
    END IF;

    SET LOCAL max_parallel_workers_per_gather = 2;
    FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) ' || q LOOP
        p_p2 := p_p2 || rec."QUERY PLAN" || E'\n';
    END LOOP;

    SET LOCAL max_parallel_workers_per_gather = 4;
    FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) ' || q LOOP
        p_p4 := p_p4 || rec."QUERY PLAN" || E'\n';
    END LOOP;

    recs_p2 := COALESCE((regexp_match(p_p2, '([0-9]+) partial records merged'))[1]::int, 0);
    recs_p4 := COALESCE((regexp_match(p_p4, '([0-9]+) partial records merged'))[1]::int, 0);
    IF recs_p2 = 0 OR recs_p4 = 0 THEN
        RAISE EXCEPTION 'radix_admit_small_budget: expected parallel partial records (p2=%, p4=%)', recs_p2, recs_p4;
    END IF;
    IF recs_p4 > 15000 THEN
        RAISE EXCEPTION 'radix_admit_small_budget: partial export thrash p4=% vs p2=%', recs_p4, recs_p2;
    END IF;

END $$;

DROP TABLE facts;
DROP EXTENSION pg_sift;
