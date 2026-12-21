-- Radix spill sizing uses a single table-size estimate and stops splitting
-- once a partition fits the dim budget.

SELECT current_setting('server_version_num')::int >= 180000 AS pg18 \gset
\if :pg18
LOAD 'pg_sift';
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET jit = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

CREATE TEMP TABLE maps (
    k text NOT NULL,
    out_k1 text NOT NULL
);

CREATE TEMP TABLE facts (
    id int PRIMARY KEY,
    k text NOT NULL,
    val int NOT NULL
);

INSERT INTO maps
SELECT 'm' || g, 'ok' || (g % 20)
FROM generate_series(1, 60000) g; -- 60k dim rows trigger radix splitting under the capped dimension budget

INSERT INTO facts
SELECT g, 'm' || (((g * 17) % 60000) + 1), g % 100
FROM generate_series(1, 100000) g; -- 100k fact rows keep the star join above parallel/spill costing thresholds

CREATE INDEX facts_col ON facts USING sift_col (id, k, val);

ANALYZE maps;
ANALYZE facts;
RESET client_min_messages;

DO $$
DECLARE
    q text := $q$
        SELECT m.out_k1, count(*) AS c, sum(f.val) AS s
        FROM facts f
        JOIN maps m ON m.k = f.k
        WHERE m.k >= 'm' AND m.out_k1 >= 'o' AND length(m.k) > 0
        GROUP BY m.out_k1
    $q$;
    p_lo text := '';
    passes_lo int;
    diff_cnt int;
    rec record;
BEGIN
    SET LOCAL work_mem = '64MB';
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE ref_res ON COMMIT DROP AS ' || q;

    SET LOCAL work_mem = '2MB';
    SET LOCAL enable_nestloop = off;
    SET LOCAL enable_hashjoin = off;
    SET LOCAL enable_mergejoin = off;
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
        p_lo := p_lo || rec."QUERY PLAN" || E'\n';
    END LOOP;

    passes_lo := COALESCE((regexp_match(p_lo, 'Lookup Passes:\s*([0-9]+)'))[1]::int, 1);
    IF passes_lo < 2 OR passes_lo > 4 THEN
        RAISE EXCEPTION 'expected 2..4 lookup passes, got %:%', passes_lo, E'\n' || p_lo;
    END IF;
    RAISE NOTICE 'ok: passes=% within budget', passes_lo;
END $$;

DROP TABLE facts, maps;
DROP EXTENSION pg_sift;
\endif
