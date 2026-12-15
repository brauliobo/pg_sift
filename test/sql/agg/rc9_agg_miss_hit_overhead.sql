SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET jit = off;
SET timezone = 'UTC';

CREATE SCHEMA rc9_miss_hit;
SET search_path = rc9_miss_hit, public;

CREATE TABLE channels (
    band int NOT NULL,
    pin text NOT NULL,
    route text NOT NULL,
    PRIMARY KEY (band, pin)
);
INSERT INTO channels VALUES
    (0, 'alpha', 'main'),
    (0, 'beta', 'main'),
    (1, 'beta', 'aux'),
    (2, 'alpha', 'aux');

CREATE TABLE readings (
    seq int PRIMARY KEY,
    device int NOT NULL,
    tick date NOT NULL,
    band int NOT NULL,
    level float8 NOT NULL,
    metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO readings
SELECT ((d - 1) * 92 + n) AS seq,
       d AS device,
       DATE '2008-03-01' + n AS tick,
       n % 4 AS band,
       ((d + n) % 29)::float8 AS level,
       jsonb_build_object('alpha', (d + n) % 23, 'beta', (d * n) % 19) AS metrics
FROM generate_series(1, 512) AS d
CROSS JOIN generate_series(0, 91) AS n;

CREATE INDEX readings_col ON readings USING sift_col (seq, device, tick, band, level, metrics)
    WITH (key_order = 'device, tick', paths = 'metrics.* float8', preagg = 'basic');
CREATE INDEX readings_map_month ON readings USING sift_preagg
    (device, date_trunc('month', tick::timestamp), band)
    WITH (base = 'readings_col', unnest = 'metrics.*', measures = 'avg(value), count(value)',
          granularity = 'granule');
CREATE INDEX readings_row_month ON readings USING sift_preagg
    (device, date_trunc('month', tick::timestamp), band)
    WITH (base = 'readings_col', measures = 'avg(level), count(level)',
          granularity = 'granule');
VACUUM (FREEZE, ANALYZE) channels, readings;

CREATE FUNCTION probe(q text, mode text)
RETURNS TABLE (
    path text,
    derived text,
    scanned int,
    stored int,
    blocks int,
    answer jsonb[]
) LANGUAGE plpgsql AS $$
DECLARE
    row_value record;
    plan jsonb;
    node jsonb;
    units jsonb;
BEGIN
    PERFORM set_config('sift.enable_agg', (mode <> 'postgres')::text, true);
    PERFORM set_config('sift.enable_scan', (mode <> 'postgres')::text, true);
    PERFORM set_config('sift.enable_col_scan', (mode <> 'postgres')::text, true);
    PERFORM set_config('sift.agg_exact_float', (mode = 'raw')::text, true);

    -- Warm query and capture exact answer
    FOR row_value IN EXECUTE q LOOP
        answer := array_append(answer, to_jsonb(row_value));
    END LOOP;
    answer := ARRAY(SELECT item FROM unnest(answer) item ORDER BY item);

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO plan;
    plan := plan->0->'Plan';
    node := jsonb_path_query_first(plan, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    units := node->'Sift'->'Granules';
    derived := node->>'Derived Index';
    scanned := coalesce((units->>'Scanned')::int, 0);
    stored := coalesce((units->>'Answered From Stored Aggregates')::int, 0);
    blocks := coalesce((plan->>'Shared Hit Blocks')::int, 0) +
              coalesce((plan->>'Shared Read Blocks')::int, 0);
    path := CASE
        WHEN scanned > 0 AND stored > 0 THEN 'mixed'
        WHEN stored > 0 THEN 'stored'
        WHEN scanned > 0 THEN 'raw'
        ELSE 'other'
    END;
    RETURN NEXT;
END
$$;

-- Phase 1: Single monthly cube (positive aligned hit + negative cross-month miss for mapped and row aggregates)
CREATE TEMP TABLE phase1 AS
WITH cases(label, want_path, want_derived, q) AS (
    VALUES
        ('map aligned hit', 'stored', 'readings_map_month', $q$
            SELECT m.key, avg((m.value #>> '{}')::float8) AS mean_v, count(*) AS n
            FROM readings r CROSS JOIN LATERAL jsonb_each(r.metrics) m
            WHERE r.tick BETWEEN '2008-04-01'::date AND '2008-04-30'::date
            GROUP BY m.key
        $q$),
        ('map cross-month miss', 'raw', NULL, $q$
            SELECT m.key, avg((m.value #>> '{}')::float8) AS mean_v, count(*) AS n
            FROM readings r CROSS JOIN LATERAL jsonb_each(r.metrics) m
            WHERE r.tick BETWEEN '2008-03-17'::date AND '2008-04-16'::date
            GROUP BY m.key
        $q$),
        ('row aligned hit', 'stored', 'readings_row_month', $q$
            SELECT r.band, avg(r.level) AS mean_v, count(*) AS n
            FROM readings r
            WHERE r.tick BETWEEN '2008-04-01'::date AND '2008-04-30'::date
            GROUP BY r.band
        $q$),
        ('row cross-month miss', 'raw', NULL, $q$
            SELECT r.band, avg(r.level) AS mean_v, count(*) AS n
            FROM readings r
            WHERE r.tick BETWEEN '2008-03-17'::date AND '2008-04-16'::date
            GROUP BY r.band
        $q$)
)
SELECT c.label, c.want_path, c.want_derived, m.mode, p.*
FROM cases c
CROSS JOIN (VALUES ('postgres'), ('raw'), ('auto')) m(mode)
CROSS JOIN LATERAL probe(c.q, m.mode) p;

SELECT a.label,
       a.path,
       a.path = a.want_path AS path_ok,
       a.derived IS NOT DISTINCT FROM a.want_derived AS derived_ok,
       a.scanned + a.stored = r.scanned AS same_units,
       CASE WHEN a.want_path = 'stored' THEN a.blocks < r.blocks ELSE a.blocks <= r.blocks END AS bounded_blocks,
       a.answer = p.answer AND r.answer = p.answer AS exact_parity
FROM phase1 a
JOIN phase1 r USING (label)
JOIN phase1 p USING (label)
WHERE a.mode = 'auto' AND r.mode = 'raw' AND p.mode = 'postgres'
ORDER BY a.label COLLATE "C";

-- Phase 2: Add daily cube with distinct + filtered buckets (multi-candidate overlap + distinct/bucket hit path)
CREATE INDEX readings_map_day ON readings USING sift_preagg (device, tick, band)
    WITH (base = 'readings_col', unnest = 'metrics.*',
          measures = 'avg(value), count(distinct seq), buckets(value, 7, 15), per_fact',
          granularity = 'granule');
VACUUM (FREEZE, ANALYZE) readings;

CREATE TEMP TABLE phase2 AS
WITH cases(label, want_path, want_derived, q) AS (
    VALUES
        ('overlap aligned month', 'stored', 'readings_map_month', $q$
            SELECT m.key, avg((m.value #>> '{}')::float8) AS mean_v, count(*) AS n
            FROM readings r CROSS JOIN LATERAL jsonb_each(r.metrics) m
            WHERE r.tick BETWEEN '2008-04-01'::date AND '2008-04-30'::date
            GROUP BY m.key
        $q$),
        ('overlap cross-month day', 'stored', 'readings_map_day', $q$
            SELECT m.key, avg((m.value #>> '{}')::float8) AS mean_v, count(*) AS n
            FROM readings r CROSS JOIN LATERAL jsonb_each(r.metrics) m
            WHERE r.tick BETWEEN '2008-03-17'::date AND '2008-04-16'::date
            GROUP BY m.key
        $q$),
        ('distinct bucket hit', 'stored', 'readings_map_day', $q$
            SELECT coalesce(c.route, m.key) AS route,
                   avg((m.value #>> '{}')::float8) AS mean_v,
                   count(DISTINCT r.seq) AS devs,
                   count(DISTINCT r.seq) FILTER (WHERE (m.value #>> '{}')::float8 >= 15) AS peaked
            FROM readings r
            CROSS JOIN LATERAL jsonb_each(r.metrics) m
            LEFT JOIN channels c ON c.band = r.band AND c.pin = m.key
            WHERE r.tick BETWEEN '2008-04-01'::date AND '2008-04-30'::date
            GROUP BY 1
        $q$)
)
SELECT c.label, c.want_path, c.want_derived, m.mode, p.*
FROM cases c
CROSS JOIN (VALUES ('postgres'), ('raw'), ('auto')) m(mode)
CROSS JOIN LATERAL probe(c.q, m.mode) p;

SELECT a.label,
       a.path,
       a.path = a.want_path AS path_ok,
       a.derived IS NOT DISTINCT FROM a.want_derived AS derived_ok,
       a.scanned = 0 AND a.stored = r.scanned AS full_stored,
       CASE WHEN a.want_derived = 'readings_map_month' THEN a.blocks < r.blocks ELSE a.blocks > 0 END AS blocks_ok,
       a.answer = p.answer AND r.answer = p.answer AS exact_parity
FROM phase2 a
JOIN phase2 r USING (label)
JOIN phase2 p USING (label)
WHERE a.mode = 'auto' AND r.mode = 'raw' AND p.mode = 'postgres'
ORDER BY a.label COLLATE "C";

DROP TABLE phase1, phase2;
DROP FUNCTION probe(text, text);
DROP TABLE readings, channels;
DROP SCHEMA rc9_miss_hit;
RESET search_path;
RESET timezone;
RESET jit;
RESET sift.async_maintenance;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
DROP EXTENSION pg_sift;
RESET client_min_messages;
