-- Materialized CTE feeding a 2-arm UNION ALL over a sift_col index with a
-- competing B-tree index must reuse memoized planning state instead of
-- re-planning orig_parse and inflating warm shared buffer hits or
-- col_f2_part_cache lookups.

SET client_min_messages = warning;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '256MB';

CREATE TABLE ents (
    id      int PRIMARY KEY,
    region  text NOT NULL
);

CREATE TABLE facts (
    id          int NOT NULL,
    entity_id   int NOT NULL,
    dim1        int NOT NULL,
    ts          date NOT NULL,
    deleted_at  timestamp,
    val         float8 NOT NULL,
    doc         jsonb NOT NULL
);

INSERT INTO ents (id, region)
SELECT e, CASE WHEN e <= 40 THEN 'R1' ELSE 'R2' END
FROM generate_series(1, 200) AS e;

INSERT INTO facts (id, entity_id, dim1, ts, deleted_at, val, doc)
SELECT
    g,
    1 + ((g - 1) % 200),
    1 + ((g - 1) % 8),
    DATE '2025-01-01' + ((g - 1) % 365),
    NULL::timestamp,
    5.0 + ((g * 7) % 50) / 10.0,
    jsonb_build_object('k1', 5.0 + ((g * 3) % 40) / 10.0, 'k2', 4.0 + ((g * 5) % 50) / 10.0)
FROM generate_series(1, 40000) AS g;

CREATE INDEX ents_region_idx ON ents (region);
CREATE INDEX facts_entity_id_idx ON facts (entity_id);
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dim1, ts, deleted_at, val, doc)
WITH (key_order = 'entity_id, ts', paths = 'doc.* float8', preagg = basic);

VACUUM ANALYZE ents, facts;

CREATE OR REPLACE FUNCTION pg_temp.plan_stats(
    sql_text text,
    use_sift boolean,
    OUT shared_hits bigint,
    OUT part_cache_hits bigint
) LANGUAGE plpgsql AS $$
DECLARE
    pc0 bigint;
    pc1 bigint;
    plan_json jsonb;
BEGIN
    IF use_sift THEN
        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
    ELSE
        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_scan = off;
        SET LOCAL sift.enable_col_scan = off;
    END IF;

    SELECT coalesce(sum(hits) FILTER (WHERE name = 'col_f2_part_cache'), 0)
    INTO pc0
    FROM sift.cache_stats('all');

    EXECUTE 'EXPLAIN (SUMMARY ON, BUFFERS, FORMAT JSON) ' || sql_text INTO plan_json;

    SELECT coalesce(sum(hits) FILTER (WHERE name = 'col_f2_part_cache'), 0)
    INTO pc1
    FROM sift.cache_stats('all');

    shared_hits := coalesce((plan_json->0->'Planning'->>'Shared Hit Blocks')::bigint, 0);
    part_cache_hits := pc1 - pc0;
END;
$$;

DO $$
DECLARE
    q_u4 text := $q$
        WITH u AS NOT MATERIALIZED (
            SELECT id, dim1, val, doc, 'q1'::text AS period FROM facts WHERE deleted_at IS NULL AND ts >= DATE '2025-01-01' AND ts < DATE '2025-04-01'
            UNION ALL
            SELECT id, dim1, val, doc, 'q2'::text AS period FROM facts WHERE deleted_at IS NULL AND ts >= DATE '2025-04-01' AND ts < DATE '2025-07-01'
            UNION ALL
            SELECT id, dim1, val, doc, 'q3'::text AS period FROM facts WHERE deleted_at IS NULL AND ts >= DATE '2025-07-01' AND ts < DATE '2025-10-01'
            UNION ALL
            SELECT id, dim1, val, doc, 'q4'::text AS period FROM facts WHERE deleted_at IS NULL AND ts >= DATE '2025-10-01' AND ts <= DATE '2025-12-31'
        )
        SELECT period, r.key AS mk, count(DISTINCT u.id) AS cnt, round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v
        FROM u
        CROSS JOIN LATERAL jsonb_each(u.doc) AS r(key, value)
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$;
    q_cte text := $q$
        WITH e AS MATERIALIZED (
            SELECT id, region
            FROM ents
            WHERE region = 'R1'
        ),
        f AS NOT MATERIALIZED (
            SELECT facts.id, facts.entity_id, facts.dim1, facts.doc, 'p1'::text AS period
            FROM facts
            JOIN e ON e.id = facts.entity_id
            WHERE facts.deleted_at IS NULL
              AND facts.ts >= DATE '2025-01-15' AND facts.ts <= DATE '2025-02-14'
            UNION ALL
            SELECT facts.id, facts.entity_id, facts.dim1, facts.doc, 'p2'::text AS period
            FROM facts
            JOIN e ON e.id = facts.entity_id
            WHERE facts.deleted_at IS NULL
              AND facts.ts >= DATE '2025-07-15' AND facts.ts <= DATE '2025-08-14'
        )
        SELECT period, r.key AS mk, count(DISTINCT f.id) AS cnt, round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v
        FROM f
        CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$;
    off_rows jsonb;
    on_rows  jsonb;
BEGIN
    SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_u4) INTO off_rows;
    SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_u4) INTO on_rows;
    IF off_rows IS DISTINCT FROM on_rows THEN
        RAISE EXCEPTION 'Parity mismatch on q_u4';
    END IF;

    SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_cte) INTO off_rows;
    SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_cte) INTO on_rows;
    IF off_rows IS DISTINCT FROM on_rows THEN
        RAISE EXCEPTION 'Parity mismatch on q_cte';
    END IF;
END;
$$;

-- Warm backend caches once
SET sift.enable_agg = off; SET sift.enable_scan = off; SET sift.enable_col_scan = off;
EXPLAIN (SUMMARY ON, FORMAT JSON)
WITH u AS NOT MATERIALIZED (
    SELECT id, dim1, val, doc, 'q1'::text AS period FROM facts WHERE deleted_at IS NULL AND ts >= DATE '2025-01-01' AND ts < DATE '2025-04-01'
    UNION ALL
    SELECT id, dim1, val, doc, 'q2'::text AS period FROM facts WHERE deleted_at IS NULL AND ts >= DATE '2025-04-01' AND ts < DATE '2025-07-01'
    UNION ALL
    SELECT id, dim1, val, doc, 'q3'::text AS period FROM facts WHERE deleted_at IS NULL AND ts >= DATE '2025-07-01' AND ts < DATE '2025-10-01'
    UNION ALL
    SELECT id, dim1, val, doc, 'q4'::text AS period FROM facts WHERE deleted_at IS NULL AND ts >= DATE '2025-10-01' AND ts <= DATE '2025-12-31'
)
SELECT period, r.key AS mk, count(DISTINCT u.id) AS cnt, round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v
FROM u
CROSS JOIN LATERAL jsonb_each(u.doc) AS r(key, value)
GROUP BY 1, 2
ORDER BY 1, 2 \g /dev/null

SET sift.enable_agg = on; SET sift.enable_scan = on; SET sift.enable_col_scan = on;
EXPLAIN (SUMMARY ON, FORMAT JSON)
WITH u AS NOT MATERIALIZED (
    SELECT id, dim1, val, doc, 'q1'::text AS period FROM facts WHERE deleted_at IS NULL AND ts >= DATE '2025-01-01' AND ts < DATE '2025-04-01'
    UNION ALL
    SELECT id, dim1, val, doc, 'q2'::text AS period FROM facts WHERE deleted_at IS NULL AND ts >= DATE '2025-04-01' AND ts < DATE '2025-07-01'
    UNION ALL
    SELECT id, dim1, val, doc, 'q3'::text AS period FROM facts WHERE deleted_at IS NULL AND ts >= DATE '2025-07-01' AND ts < DATE '2025-10-01'
    UNION ALL
    SELECT id, dim1, val, doc, 'q4'::text AS period FROM facts WHERE deleted_at IS NULL AND ts >= DATE '2025-10-01' AND ts <= DATE '2025-12-31'
)
SELECT period, r.key AS mk, count(DISTINCT u.id) AS cnt, round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v
FROM u
CROSS JOIN LATERAL jsonb_each(u.doc) AS r(key, value)
GROUP BY 1, 2
ORDER BY 1, 2 \g /dev/null

SET sift.enable_agg = off; SET sift.enable_scan = off; SET sift.enable_col_scan = off;
EXPLAIN (SUMMARY ON, FORMAT JSON)
WITH e AS MATERIALIZED (
    SELECT id, region
    FROM ents
    WHERE region = 'R1'
),
f AS NOT MATERIALIZED (
    SELECT facts.id, facts.entity_id, facts.dim1, facts.doc, 'p1'::text AS period
    FROM facts
    JOIN e ON e.id = facts.entity_id
    WHERE facts.deleted_at IS NULL
      AND facts.ts >= DATE '2025-01-15' AND facts.ts <= DATE '2025-02-14'
    UNION ALL
    SELECT facts.id, facts.entity_id, facts.dim1, facts.doc, 'p2'::text AS period
    FROM facts
    JOIN e ON e.id = facts.entity_id
    WHERE facts.deleted_at IS NULL
      AND facts.ts >= DATE '2025-07-15' AND facts.ts <= DATE '2025-08-14'
)
SELECT period, r.key AS mk, count(DISTINCT f.id) AS cnt, round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v
FROM f
CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
GROUP BY 1, 2
ORDER BY 1, 2 \g /dev/null

SET sift.enable_agg = on; SET sift.enable_scan = on; SET sift.enable_col_scan = on;
EXPLAIN (SUMMARY ON, FORMAT JSON)
WITH e AS MATERIALIZED (
    SELECT id, region
    FROM ents
    WHERE region = 'R1'
),
f AS NOT MATERIALIZED (
    SELECT facts.id, facts.entity_id, facts.dim1, facts.doc, 'p1'::text AS period
    FROM facts
    JOIN e ON e.id = facts.entity_id
    WHERE facts.deleted_at IS NULL
      AND facts.ts >= DATE '2025-01-15' AND facts.ts <= DATE '2025-02-14'
    UNION ALL
    SELECT facts.id, facts.entity_id, facts.dim1, facts.doc, 'p2'::text AS period
    FROM facts
    JOIN e ON e.id = facts.entity_id
    WHERE facts.deleted_at IS NULL
      AND facts.ts >= DATE '2025-07-15' AND facts.ts <= DATE '2025-08-14'
)
SELECT period, r.key AS mk, count(DISTINCT f.id) AS cnt, round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v
FROM f
CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
GROUP BY 1, 2
ORDER BY 1, 2 \g /dev/null

-- Measure col_f2_part_cache hits for q_u4 and q_cte
SELECT pc_u4_on, pc_cte_on FROM (
    SELECT (SELECT part_cache_hits FROM pg_temp.plan_stats(q_u4, true)) AS pc_u4_on,
           (SELECT part_cache_hits FROM pg_temp.plan_stats(q_cte, true)) AS pc_cte_on
    FROM (SELECT
        $q$
        WITH u AS NOT MATERIALIZED (
            SELECT id, dim1, val, doc, 'q1'::text AS period FROM facts WHERE deleted_at IS NULL AND ts >= DATE '2025-01-01' AND ts < DATE '2025-04-01'
            UNION ALL
            SELECT id, dim1, val, doc, 'q2'::text AS period FROM facts WHERE deleted_at IS NULL AND ts >= DATE '2025-04-01' AND ts < DATE '2025-07-01'
            UNION ALL
            SELECT id, dim1, val, doc, 'q3'::text AS period FROM facts WHERE deleted_at IS NULL AND ts >= DATE '2025-07-01' AND ts < DATE '2025-10-01'
            UNION ALL
            SELECT id, dim1, val, doc, 'q4'::text AS period FROM facts WHERE deleted_at IS NULL AND ts >= DATE '2025-10-01' AND ts <= DATE '2025-12-31'
        )
        SELECT period, r.key AS mk, count(DISTINCT u.id) AS cnt, round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v
        FROM u
        CROSS JOIN LATERAL jsonb_each(u.doc) AS r(key, value)
        GROUP BY 1, 2
        ORDER BY 1, 2
        $q$ AS q_u4,
        $q$
        WITH e AS MATERIALIZED (
            SELECT id, region
            FROM ents
            WHERE region = 'R1'
        ),
        f AS NOT MATERIALIZED (
            SELECT facts.id, facts.entity_id, facts.dim1, facts.doc, 'p1'::text AS period
            FROM facts
            JOIN e ON e.id = facts.entity_id
            WHERE facts.deleted_at IS NULL
              AND facts.ts >= DATE '2025-01-15' AND facts.ts <= DATE '2025-02-14'
            UNION ALL
            SELECT facts.id, facts.entity_id, facts.dim1, facts.doc, 'p2'::text AS period
            FROM facts
            JOIN e ON e.id = facts.entity_id
            WHERE facts.deleted_at IS NULL
              AND facts.ts >= DATE '2025-07-15' AND facts.ts <= DATE '2025-08-14'
        )
        SELECT period, r.key AS mk, count(DISTINCT f.id) AS cnt, round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v
        FROM f
        CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
        GROUP BY 1, 2
        ORDER BY 1, 2
        $q$ AS q_cte
    ) qs
) s \gset

-- Measure warm relation buffer hits (fact table + sift index only, excluding catalog reads)
SELECT pg_stat_force_next_flush(), pg_sleep(0.05), pg_stat_clear_snapshot() \g /dev/null
SELECT coalesce((SELECT heap_blks_hit + heap_blks_read + coalesce(toast_blks_hit + toast_blks_read, 0) FROM pg_statio_user_tables WHERE relname = 'facts'), 0)
     + coalesce((SELECT idx_blks_hit + idx_blks_read FROM pg_statio_user_indexes WHERE indexrelname = 'facts_col'), 0) AS rel0 \gset

SET sift.enable_agg = off; SET sift.enable_scan = off; SET sift.enable_col_scan = off;
EXPLAIN (SUMMARY ON, FORMAT JSON)
WITH e AS MATERIALIZED (
    SELECT id, region
    FROM ents
    WHERE region = 'R1'
),
f AS NOT MATERIALIZED (
    SELECT facts.id, facts.entity_id, facts.dim1, facts.doc, 'p1'::text AS period
    FROM facts
    JOIN e ON e.id = facts.entity_id
    WHERE facts.deleted_at IS NULL
      AND facts.ts >= DATE '2025-01-15' AND facts.ts <= DATE '2025-02-14'
    UNION ALL
    SELECT facts.id, facts.entity_id, facts.dim1, facts.doc, 'p2'::text AS period
    FROM facts
    JOIN e ON e.id = facts.entity_id
    WHERE facts.deleted_at IS NULL
      AND facts.ts >= DATE '2025-07-15' AND facts.ts <= DATE '2025-08-14'
)
SELECT period, r.key AS mk, count(DISTINCT f.id) AS cnt, round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v
FROM f
CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
GROUP BY 1, 2
ORDER BY 1, 2 \g /dev/null

SELECT pg_stat_force_next_flush(), pg_sleep(0.05), pg_stat_clear_snapshot() \g /dev/null
SELECT coalesce((SELECT heap_blks_hit + heap_blks_read + coalesce(toast_blks_hit + toast_blks_read, 0) FROM pg_statio_user_tables WHERE relname = 'facts'), 0)
     + coalesce((SELECT idx_blks_hit + idx_blks_read FROM pg_statio_user_indexes WHERE indexrelname = 'facts_col'), 0) AS rel1 \gset

SET sift.enable_agg = on; SET sift.enable_scan = on; SET sift.enable_col_scan = on;
EXPLAIN (SUMMARY ON, FORMAT JSON)
WITH e AS MATERIALIZED (
    SELECT id, region
    FROM ents
    WHERE region = 'R1'
),
f AS NOT MATERIALIZED (
    SELECT facts.id, facts.entity_id, facts.dim1, facts.doc, 'p1'::text AS period
    FROM facts
    JOIN e ON e.id = facts.entity_id
    WHERE facts.deleted_at IS NULL
      AND facts.ts >= DATE '2025-01-15' AND facts.ts <= DATE '2025-02-14'
    UNION ALL
    SELECT facts.id, facts.entity_id, facts.dim1, facts.doc, 'p2'::text AS period
    FROM facts
    JOIN e ON e.id = facts.entity_id
    WHERE facts.deleted_at IS NULL
      AND facts.ts >= DATE '2025-07-15' AND facts.ts <= DATE '2025-08-14'
)
SELECT period, r.key AS mk, count(DISTINCT f.id) AS cnt, round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v
FROM f
CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
GROUP BY 1, 2
ORDER BY 1, 2 \g /dev/null

SELECT pg_stat_force_next_flush(), pg_sleep(0.05), pg_stat_clear_snapshot() \g /dev/null
SELECT coalesce((SELECT heap_blks_hit + heap_blks_read + coalesce(toast_blks_hit + toast_blks_read, 0) FROM pg_statio_user_tables WHERE relname = 'facts'), 0)
     + coalesce((SELECT idx_blks_hit + idx_blks_read FROM pg_statio_user_indexes WHERE indexrelname = 'facts_col'), 0) AS rel2 \gset

SELECT :pc_u4_on <= 2 AS q_u4_pc_ok,
       :pc_cte_on <= 4 AS q_cte_pc_ok,
       (:rel2 - :rel1) - (:rel1 - :rel0) <= 2 AS q_cte_rel_buffers_ok;

DROP TABLE ents, facts;
