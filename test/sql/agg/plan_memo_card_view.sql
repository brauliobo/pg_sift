-- Regression test: memoizing per-index snapshot, card view, and store stats
-- in sift_col_plan_memo() keeps col_f2_part_cache hits <= 2 per index per
-- planning cycle on a 4-arm UNION ALL, preserves exact parity, and refreshes
-- after DML/ANALYZE.

\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '256MB';

CREATE TABLE memo_cv_facts (
    id          int NOT NULL,
    entity_id   int NOT NULL,
    dim1        int NOT NULL,
    ts          date NOT NULL,
    deleted_at  timestamp,
    val         float8 NOT NULL,
    doc         jsonb NOT NULL
);

INSERT INTO memo_cv_facts (id, entity_id, dim1, ts, deleted_at, val, doc)
SELECT
    g,
    1 + ((g - 1) % 200),
    1 + ((g - 1) % 8),
    DATE '2025-01-01' + ((g - 1) % 365),
    NULL::timestamp,
    5.0 + ((g * 7) % 50) / 10.0,
    jsonb_build_object('k1', 5.0 + ((g * 3) % 40) / 10.0, 'k2', 4.0 + ((g * 5) % 50) / 10.0)
FROM generate_series(1, 40000) AS g;

CREATE INDEX memo_cv_facts_col ON memo_cv_facts
USING sift_col (id, entity_id, dim1, ts, deleted_at, val, doc)
WITH (key_order = 'entity_id, ts', paths = 'doc.* float8', preagg = basic);

VACUUM ANALYZE memo_cv_facts;

CREATE OR REPLACE FUNCTION pg_temp.memo_cv_plan_hits(
    sql_text text,
    OUT part_cache_hits bigint
) LANGUAGE plpgsql AS $$
DECLARE
    pc0 bigint;
    pc1 bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;

    SELECT coalesce(sum(hits) FILTER (WHERE name = 'col_f2_part_cache'), 0)
    INTO pc0
    FROM sift.cache_stats('all');

    EXECUTE 'EXPLAIN (SUMMARY ON, FORMAT JSON) ' || sql_text;

    SELECT coalesce(sum(hits) FILTER (WHERE name = 'col_f2_part_cache'), 0)
    INTO pc1
    FROM sift.cache_stats('all');

    part_cache_hits := pc1 - pc0;
END;
$$;

DO $$
DECLARE
    q_u4 text := $q$
        WITH u AS NOT MATERIALIZED (
            SELECT id, dim1, val, doc, 'q1'::text AS period FROM memo_cv_facts WHERE deleted_at IS NULL AND ts >= DATE '2025-01-01' AND ts < DATE '2025-04-01'
            UNION ALL
            SELECT id, dim1, val, doc, 'q2'::text AS period FROM memo_cv_facts WHERE deleted_at IS NULL AND ts >= DATE '2025-04-01' AND ts < DATE '2025-07-01'
            UNION ALL
            SELECT id, dim1, val, doc, 'q3'::text AS period FROM memo_cv_facts WHERE deleted_at IS NULL AND ts >= DATE '2025-07-01' AND ts < DATE '2025-10-01'
            UNION ALL
            SELECT id, dim1, val, doc, 'q4'::text AS period FROM memo_cv_facts WHERE deleted_at IS NULL AND ts >= DATE '2025-10-01' AND ts <= DATE '2025-12-31'
        )
        SELECT period, r.key AS mk, count(DISTINCT u.id) AS cnt, round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v
        FROM u
        CROSS JOIN LATERAL jsonb_each(u.doc) AS r(key, value)
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$;
    off_rows jsonb;
    on_rows  jsonb;
    hits     bigint;
BEGIN
    -- Exact parity before DML
    SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_u4) INTO off_rows;
    SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_u4) INTO on_rows;
    IF off_rows IS DISTINCT FROM on_rows THEN
        RAISE EXCEPTION 'Parity mismatch on q_u4 before DML';
    END IF;

    -- Warm backend caches once, then measure one planning cycle
    PERFORM * FROM pg_temp.memo_cv_plan_hits(q_u4);
    SELECT part_cache_hits INTO hits FROM pg_temp.memo_cv_plan_hits(q_u4);
    IF hits > 2 THEN
        RAISE EXCEPTION 'FAIL: 4-arm UNION ALL hit col_f2_part_cache % times (expected <= 2)', hits;
    END IF;

    -- Insert more rows, ANALYZE, verify fresh plan sees new stats and stays accurate
    INSERT INTO memo_cv_facts (id, entity_id, dim1, ts, deleted_at, val, doc)
    SELECT
        40000 + g,
        1 + ((g - 1) % 200),
        1 + ((g - 1) % 8),
        DATE '2025-01-01' + ((g - 1) % 365),
        NULL::timestamp,
        10.0,
        jsonb_build_object('k1', 10.0, 'k2', 8.0)
    FROM generate_series(1, 2000) AS g;
    ANALYZE memo_cv_facts;

    SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_u4) INTO off_rows;
    SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_u4) INTO on_rows;
    IF off_rows IS DISTINCT FROM on_rows THEN
        RAISE EXCEPTION 'Parity mismatch on q_u4 after DML/ANALYZE';
    END IF;

    SELECT part_cache_hits INTO hits FROM pg_temp.memo_cv_plan_hits(q_u4);
    IF hits > 2 THEN
        RAISE EXCEPTION 'FAIL after DML: 4-arm UNION ALL hit col_f2_part_cache % times (expected <= 2)', hits;
    END IF;
END;
$$;

SELECT 'ok' AS status;
DROP TABLE memo_cv_facts;

DROP EXTENSION pg_sift;
