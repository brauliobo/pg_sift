-- Wave 2D: Full sift_preagg coverage across scalar dimensions (channel, region, segment)
-- and multi-dimension breakdowns for both map-unnest (metrics.*) and array-unnest (items[]).
-- Guards against missed preagg use when dimension columns are present in the sift_preagg key list
-- (respecting SIFT_PREAGG_MAX_DIMS = 4).
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE facts (
    id         int4 PRIMARY KEY,
    tenant_id  int4 NOT NULL,
    channel_id int4 NOT NULL,
    region     text NOT NULL,
    segment    text NOT NULL,
    event_date date NOT NULL,
    metrics    jsonb NOT NULL,
    items      jsonb NOT NULL CHECK (jsonb_typeof(items) = 'array'),
    deleted_at timestamptz
);

INSERT INTO facts
SELECT g,
       (g % 6) + 1,
       (g % 4) + 1,
       (ARRAY['us', 'de', 'fr', 'br'])[(g % 4) + 1],
       (ARRAY['solo', 'pair', 'group'])[(g % 3) + 1],
       DATE '2025-01-01' + (g % 180),
       jsonb_build_object('m1', ((g % 10) + 1)::float8, 'm2', (((g * 3) % 10) + 1)::float8),
       jsonb_build_array(
           jsonb_build_object('lvl1', 'c' || ((g % 5) + 1), 'lvl2', 's' || ((g % 3) + 1), 'tag', CASE WHEN g % 2 = 0 THEN 'pos' ELSE 'neg' END, 'val', ((g % 10) + 1)::float8)
       ),
       NULL
FROM generate_series(1, 8192) g;

CREATE INDEX facts_col ON facts USING sift_col (id, tenant_id, channel_id, region, segment, event_date, metrics, items, deleted_at)
    WITH (
        key_order = 'tenant_id, event_date',
        paths = 'metrics.* float8, items[]{lvl1 astext, lvl2 astext, tag astext, val float8}',
        preagg = 'basic'
    );

-- 6-dim map preagg (5 explicit keys + implicit map key = 6 dims, exceeding legacy 4-dim cap)
CREATE INDEX facts_metrics_preagg ON facts
    USING sift_preagg (tenant_id, date_trunc('month', event_date::timestamp), channel_id, region, segment)
    WITH (
        base        = 'facts_col',
        unnest      = 'metrics.*',
        measures    = 'avg(value), count(distinct id), count(distinct tenant_id), buckets(value, 6.0, 8.0), per_fact',
        granularity = 'granule'
    )
    WHERE deleted_at IS NULL;

-- 6-dim array preagg (4 explicit keys + 2 dims = 6 dims, exceeding legacy 4-dim cap)
CREATE INDEX facts_items_channel_preagg ON facts
    USING sift_preagg (tenant_id, date_trunc('month', event_date::timestamp), channel_id, region)
    WITH (
        base         = 'facts_col',
        unnest       = 'items',
        dims         = 'lvl1, lvl2',
        measures     = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
        element_enum = 'tag',
        granularity  = 'granule'
    )
    WHERE deleted_at IS NULL;

ANALYZE facts;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE d int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'CREATE TEMP TABLE _s ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'CREATE TEMP TABLE _p ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO d FROM (
        (SELECT * FROM _s EXCEPT ALL SELECT * FROM _p)
        UNION ALL
        (SELECT * FROM _p EXCEPT ALL SELECT * FROM _s)
    ) x;
    RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.plan_json(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN j::text;
END $$;

-- 12a. Map-unnest multi-dim breakdown (channel_id, segment) must hit facts_metrics_preagg
SELECT pg_temp.check_parity($$
    SELECT f.channel_id, f.segment, kv.key,
           round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS avg_v,
           count(DISTINCT f.id) AS fact_cnt
    FROM facts f, LATERAL jsonb_each(f.metrics) AS kv(key, value)
    WHERE f.deleted_at IS NULL
      AND f.tenant_id IN (1, 2, 3)
      AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-06-30'
    GROUP BY 1, 2, 3
    ORDER BY 1, 2, 3
$$) AS map_multidim_parity;

SELECT (p ~ 'facts_metrics_preagg' OR p ~ 'Pre-Aggregated Granules') AS map_multidim_preagg
FROM (
    SELECT pg_temp.plan_json($$
        SELECT f.channel_id, f.segment, kv.key,
               round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS avg_v,
               count(DISTINCT f.id) AS fact_cnt
        FROM facts f, LATERAL jsonb_each(f.metrics) AS kv(key, value)
        WHERE f.deleted_at IS NULL
          AND f.tenant_id IN (1, 2, 3)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-06-30'
        GROUP BY 1, 2, 3
        ORDER BY 1, 2, 3
    $$) AS p
) q;

-- 12b. Array-unnest two-level breakdown by channel_id (no month) must hit facts_items_channel_preagg
SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, f.channel_id, it.lvl1, avg(it.val) AS v, count(it.val) AS n
        FROM facts f, LATERAL jsonb_to_recordset(f.items) AS it(lvl1 text, lvl2 text, tag text, val float8)
        WHERE f.deleted_at IS NULL
          AND f.tenant_id IN (1, 2, 3)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-06-30'
          AND it.val IS NOT NULL
        GROUP BY 1, 2, 3
    )
    SELECT channel_id, lvl1, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS fact_cnt
    FROM per_fact
    GROUP BY 1, 2
    ORDER BY 1, 2
$$) AS items_channel_parity;

SELECT (p ~ 'facts_items_channel_preagg' OR p ~ 'Pre-Aggregated Granules') AS items_channel_preagg
FROM (
    SELECT pg_temp.plan_json($$
        WITH per_fact AS (
            SELECT f.id, f.channel_id, it.lvl1, avg(it.val) AS v, count(it.val) AS n
            FROM facts f, LATERAL jsonb_to_recordset(f.items) AS it(lvl1 text, lvl2 text, tag text, val float8)
            WHERE f.deleted_at IS NULL
              AND f.tenant_id IN (1, 2, 3)
              AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-06-30'
              AND it.val IS NOT NULL
            GROUP BY 1, 2, 3
        )
        SELECT channel_id, lvl1, avg(v) AS avg_v, sum(n) AS total_n, count(*) AS fact_cnt
        FROM per_fact
        GROUP BY 1, 2
        ORDER BY 1, 2
    $$) AS p
) q;
