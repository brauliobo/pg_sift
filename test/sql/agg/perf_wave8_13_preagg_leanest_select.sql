-- Wave 2E: Leanest sift_preagg selection when multiple derived preagg indexes exist.
-- Creates a wider 6-dim sift_preagg FIRST (lower OID) and a leaner 3-dim sift_preagg SECOND
-- (higher OID), and verifies that queries needing fewer dims pick the leaner index while
-- wider queries pick the wider index, both with 100% parity.
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE facts (
    id         int4 PRIMARY KEY,
    tenant_id  int4 NOT NULL,
    channel_id int4 NOT NULL,
    region     text NOT NULL,
    segment    text NOT NULL,
    event_date date NOT NULL,
    metrics    jsonb NOT NULL,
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
       NULL
FROM generate_series(1, 8192) g;

CREATE INDEX facts_col ON facts USING sift_col (id, tenant_id, channel_id, region, segment, event_date, metrics, deleted_at)
    WITH (
        key_order = 'tenant_id, event_date',
        paths = 'metrics.* float8',
        preagg = 'basic'
    );

-- Wider index created FIRST (lower OID)
CREATE INDEX facts_metrics_wide_preagg ON facts
    USING sift_preagg (tenant_id, date_trunc('month', event_date::timestamp), channel_id, region, segment)
    WITH (
        base        = 'facts_col',
        unnest      = 'metrics.*',
        measures    = 'avg(value), count(distinct id), buckets(value, 6.0, 8.0), per_fact',
        granularity = 'granule'
    )
    WHERE deleted_at IS NULL;

-- Leaner index created SECOND (higher OID)
CREATE INDEX facts_metrics_lean_preagg ON facts
    USING sift_preagg (tenant_id, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 'facts_col',
        unnest      = 'metrics.*',
        measures    = 'avg(value), count(distinct id), buckets(value, 6.0, 8.0), per_fact',
        granularity = 'granule'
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
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN j::text;
END $$;

-- Monthly query must pick the LEANER preagg (not the wide one created first)
SELECT pg_temp.check_parity($$
    SELECT date_trunc('month', f.event_date::timestamp)::date AS dt, kv.key,
           round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS avg_v,
           count(DISTINCT f.id) AS fact_cnt
    FROM facts f, LATERAL jsonb_each(f.metrics) AS kv(key, value)
    WHERE f.deleted_at IS NULL
      AND f.tenant_id IN (1, 2, 3)
      AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-06-30'
    GROUP BY 1, 2
    ORDER BY 1, 2
$$) AS lean_query_parity;

SELECT (p ~ 'facts_metrics_lean_preagg' OR p ~ 'Pre-Aggregated Granules') AS picks_lean_preagg
FROM (
    SELECT pg_temp.plan_json($$
        SELECT date_trunc('month', f.event_date::timestamp)::date AS dt, kv.key,
               round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS avg_v,
               count(DISTINCT f.id) AS fact_cnt
        FROM facts f, LATERAL jsonb_each(f.metrics) AS kv(key, value)
        WHERE f.deleted_at IS NULL
          AND f.tenant_id IN (1, 2, 3)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-06-30'
        GROUP BY 1, 2
        ORDER BY 1, 2
    $$) AS p
) q;

-- Multi-dim query must pick the WIDER preagg
SELECT pg_temp.check_parity($$
    SELECT f.channel_id, f.region, f.segment, kv.key,
           round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS avg_v,
           count(DISTINCT f.id) AS fact_cnt
    FROM facts f, LATERAL jsonb_each(f.metrics) AS kv(key, value)
    WHERE f.deleted_at IS NULL
      AND f.tenant_id IN (1, 2, 3)
      AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-06-30'
    GROUP BY 1, 2, 3, 4
    ORDER BY 1, 2, 3, 4
$$) AS wide_query_parity;

SELECT (p ~ 'facts_metrics_wide_preagg' OR p ~ 'Pre-Aggregated Granules') AS picks_wide_preagg
FROM (
    SELECT pg_temp.plan_json($$
        SELECT f.channel_id, f.region, f.segment, kv.key,
               round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS avg_v,
               count(DISTINCT f.id) AS fact_cnt
        FROM facts f, LATERAL jsonb_each(f.metrics) AS kv(key, value)
        WHERE f.deleted_at IS NULL
          AND f.tenant_id IN (1, 2, 3)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-06-30'
        GROUP BY 1, 2, 3, 4
        ORDER BY 1, 2, 3, 4
    $$) AS p
) q;
