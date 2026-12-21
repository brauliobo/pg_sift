-- Dense bitmap stays dense under low work_mem when the child stream is unordered
-- (planner dense_span unknown, e.g. HashAggregate over UNION). Using planned row
-- count in dense_fits_hash prevents evicting on row 2 and spilling into multi-pass.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET jit = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    ts date NOT NULL,
    val double precision NOT NULL
);

CREATE TABLE mem1 (
    scope_id int NOT NULL,
    k1 int NOT NULL
);

INSERT INTO facts
SELECT g, ((g * 7919) % 1000000) + 1, DATE '2025-01-01' + (g % 365), (g % 100)::double precision
FROM generate_series(1, 80000) g; -- 80k dim rows stress dense-bitmap sizing under low work_mem

INSERT INTO mem1
SELECT 1, (g * 8) % 1000000 + 1
FROM generate_series(1, 120000) g; -- 120k fact rows keep the unordered child stream large enough to trigger eviction

CREATE INDEX facts_col ON facts USING sift_col (k1, ts, val);
ANALYZE facts;
ANALYZE mem1;

DO $$
DECLARE
    q text := $q$
        SELECT count(*) AS n, sum(val) AS s
        FROM facts
        WHERE k1 IN (
            SELECT k1 FROM mem1 WHERE scope_id = 1
            UNION
            SELECT k1 FROM mem1 WHERE scope_id = 2
        )
    $q$;
    plan_txt text := '';
    passes int;
    scan_temp_w int;
    child_temp_w int;
    diff_cnt int;
    rec record;
BEGIN
    SET LOCAL work_mem = '2MB';
    SET LOCAL enable_nestloop = off;
    SET LOCAL enable_indexscan = off;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE ref_res ON COMMIT DROP AS ' || q;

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
        RAISE EXCEPTION 'parity mismatch: diff=%', diff_cnt;
    END IF;

    FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) ' || q LOOP
        plan_txt := plan_txt || rec."QUERY PLAN" || E'\n';
    END LOOP;

    IF plan_txt !~ 'Custom Scan \(Sift Aggregate\)' THEN
        RAISE EXCEPTION 'expected Custom Scan (Sift Aggregate), got:%', E'\n' || plan_txt;
    END IF;

    passes := COALESCE((regexp_match(plan_txt, 'Lookup Passes:\s*([0-9]+)'))[1]::int, 1);
    scan_temp_w := COALESCE((regexp_match(plan_txt, '  Buffers: shared hit=[0-9]+, temp read=[0-9]+ written=([0-9]+)'))[1]::int, 0);
    child_temp_w := COALESCE((regexp_match(split_part(plan_txt, 'HashAggregate', 2), 'Buffers: shared hit=[0-9]+, temp read=[0-9]+ written=([0-9]+)'))[1]::int, 0);

    IF passes <> 1 THEN
        RAISE EXCEPTION 'expected 1 Lookup Pass, got %:%', passes, E'\n' || plan_txt;
    END IF;

    IF scan_temp_w > child_temp_w THEN
        RAISE EXCEPTION 'expected no Sift temp writes, got scan=% child=%:%', scan_temp_w, child_temp_w, E'\n' || plan_txt;
    END IF;

    RAISE NOTICE 'star_dense_bitmap_low_mem: ok (passes=%, sift_temp_written=%, diff=%)',
        passes, scan_temp_w - child_temp_w, diff_cnt;
END $$;

DROP TABLE facts, mem1 CASCADE;
DROP EXTENSION pg_sift;
