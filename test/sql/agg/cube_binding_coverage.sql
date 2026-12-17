-- RC9 Lane 1: Overlapping coarse/fine & narrow/wide/split map cube binding,
-- coverage-first selection ahead of byte-size tie breaks, proven zone-constant
-- wins, and per-execution impossible-binding avoidance.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=512';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET jit = off;

CREATE TEMP TABLE rc9_ticks (
    id         int4 PRIMARY KEY,
    device_id  int4 NOT NULL,
    cluster_id int4 NOT NULL,
    channel_id int4 NOT NULL,
    band_id    int4 NOT NULL,
    slot_id    int4 NOT NULL,
    zone_code  text NOT NULL,
    ts         date NOT NULL,
    metrics    jsonb NOT NULL,
    samples    jsonb NOT NULL CHECK (jsonb_typeof(samples) = 'array')
);

CREATE TEMP TABLE rc9_channels (
    channel_id int4 NOT NULL,
    metric_key text NOT NULL,
    label      text NOT NULL,
    PRIMARY KEY (channel_id, metric_key)
);
INSERT INTO rc9_channels VALUES
    (1, 'm1', 'north'), (2, 'm1', 'south'),
    (1, 'm2', 'south'), (2, 'm2', 'north');

-- 4 devices x 512 rows each = 2048 rows (4 granules, sorted by device_id, ts).
-- cluster_id is constant per device_id (proven zone-constant per granule).
-- band_id, zone_code, slot_id vary within every granule.
INSERT INTO rc9_ticks
SELECT g,
       (g % 4) + 1,
       ((g % 4) + 1) * 10,
       ((g / 4) % 2) + 1,
       ((g / 8) % 4) + 1,
       ((g / 16) % 3) + 1,
       'z' || (((g / 12) % 3) + 1),
       make_date(2022 + ((g / 4) % 3), 1, 1) + ((g / 12) % 120),
       jsonb_build_object('m1', ((g % 11) + 1)::float8, 'm2', (((g * 3) % 13) + 1)::float8),
       jsonb_build_array(
           jsonb_build_object('k1', 'b' || ((g % 3) + 1), 'val', ((g % 10) + 1)::float8)
       )
FROM generate_series(0, 2047) g;

VACUUM (FREEZE, ANALYZE) rc9_ticks, rc9_channels;

CREATE INDEX rc9_ticks_col ON rc9_ticks
    USING sift_col (id, device_id, cluster_id, channel_id, band_id, slot_id, zone_code, ts, metrics, samples)
    WITH (
        key_order = 'device_id, ts',
        paths = 'metrics.* float8, samples[]{k1 astext, val float8}',
        preagg = 'off',
        track_changes = 'id'
    );

CREATE INDEX rc9_map_month ON rc9_ticks
    USING sift_preagg (device_id, date_trunc('month', ts::timestamp), channel_id)
    WITH (base = 'rc9_ticks_col', unnest = 'metrics.*', measures = 'avg(value), count(value)', granularity = 'granule');

CREATE INDEX rc9_map_day ON rc9_ticks
    USING sift_preagg (device_id, date_trunc('day', ts::timestamp), channel_id)
    WITH (base = 'rc9_ticks_col', unnest = 'metrics.*', measures = 'avg(value), count(value)', granularity = 'granule');

CREATE INDEX rc9_map_wide ON rc9_ticks
    USING sift_preagg (device_id, date_trunc('day', ts::timestamp), channel_id, zone_code, band_id)
    WITH (base = 'rc9_ticks_col', unnest = 'metrics.*', measures = 'avg(value), count(value)', granularity = 'granule');

CREATE INDEX rc9_two_narrow ON rc9_ticks
    USING sift_preagg (device_id, date_trunc('day', ts::timestamp))
    WITH (base = 'rc9_ticks_col', unnest = 'samples', dims = 'k1', measures = 'avg(val), count(val), per_fact', granularity = 'granule');

CREATE INDEX rc9_two_wide ON rc9_ticks
    USING sift_preagg (device_id, band_id, date_trunc('day', ts::timestamp))
    WITH (base = 'rc9_ticks_col', unnest = 'samples', dims = 'k1', measures = 'avg(val), count(val), per_fact', granularity = 'granule');

CREATE FUNCTION pg_temp.check_map(q text)
RETURNS TABLE (chosen text, stored int, scanned int, misses bigint, parity boolean)
LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    node jsonb;
    prev bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL enable_seqscan = off;
    SELECT coalesce(sum(units), 0) INTO prev
    FROM sift.col_rollup_misses() WHERE rel = 'rc9_ticks_col'::regclass;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) ' || q INTO j;
    node := jsonb_path_query_first(j, 'lax $.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    chosen := COALESCE(node ->> 'Derived Index', 'none');
    stored := COALESCE((node #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0);
    scanned := COALESCE((node #>> '{Sift,Granules,Scanned}')::int, 0);
    SELECT coalesce(sum(units), 0) - prev INTO misses
    FROM sift.col_rollup_misses() WHERE rel = 'rc9_ticks_col'::regclass;
    EXECUTE 'CREATE TEMP TABLE _acc AS ' || q;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL enable_seqscan = on;
    EXECUTE 'CREATE TEMP TABLE _ref AS ' || q;
    SELECT NOT EXISTS (
        (TABLE _acc EXCEPT ALL TABLE _ref)
        UNION ALL
        (TABLE _ref EXCEPT ALL TABLE _acc)
    ) AND EXISTS (TABLE _ref) INTO parity;
    DROP TABLE _acc, _ref;
    RETURN NEXT;
END $$;

-- 1. Overlapping monthly vs daily cubes across several years (aligned vs partial)
SELECT y AS yr, aligned, p.*
FROM generate_series(2022, 2024) y
CROSS JOIN (VALUES (false), (true)) a(aligned)
CROSS JOIN LATERAL pg_temp.check_map(format($$
    SELECT t.device_id, c.label, count(*) AS n,
           round(avg((m.value #>> '{}')::float8)::numeric, 4) AS avg_v
    FROM rc9_ticks t
    CROSS JOIN LATERAL jsonb_each(t.metrics) AS m(key, value)
    LEFT JOIN rc9_channels c ON c.channel_id = t.channel_id AND c.metric_key = m.key
    WHERE t.ts >= %L::date AND t.ts <= %L::date
    GROUP BY 1, 2
$$, make_date(y, 2, CASE WHEN aligned THEN 1 ELSE 10 END),
    make_date(y, 3, CASE WHEN aligned THEN 1 ELSE 10 END) - 1)) p
ORDER BY 2, 1;

-- 2. Range joins: month-aligned envelope with partial-month inner edges vs aligned windows
CREATE TEMP TABLE rc9_windows (
    w_id int4 PRIMARY KEY,
    kind text NOT NULL,
    lo   date NOT NULL,
    hi   date NOT NULL
);
INSERT INTO rc9_windows VALUES
    (1, 'partial', DATE '2022-01-01', DATE '2022-02-15'),
    (2, 'partial', DATE '2024-02-16', DATE '2024-04-30'),
    (3, 'aligned', DATE '2022-01-01', DATE '2022-03-31'),
    (4, 'aligned', DATE '2024-01-01', DATE '2024-04-30');
ANALYZE rc9_windows;

SELECT k.kind, p.*
FROM (VALUES ('partial'), ('aligned')) k(kind)
CROSS JOIN LATERAL pg_temp.check_map(format($$
    SELECT w.w_id, t.device_id, m.key, count(*) AS n,
           round(avg((m.value #>> '{}')::float8)::numeric, 4) AS avg_v
    FROM rc9_ticks t
    JOIN rc9_windows w ON t.ts BETWEEN w.lo AND w.hi AND w.kind = %L
    CROSS JOIN LATERAL jsonb_each(t.metrics) AS m(key, value)
    GROUP BY 1, 2, 3
$$, k.kind)) p
ORDER BY 1;

-- 3. Narrow vs wide daily cubes: integer & text grouping keys, proven zone-const, impossible key
SELECT a.attr, p.*
FROM (VALUES ('device_id'), ('zone_code'), ('band_id'), ('cluster_id'), ('slot_id')) a(attr)
CROSS JOIN LATERAL pg_temp.check_map(format($$
    SELECT t.%I, c.label, count(*) AS n,
           round(avg((m.value #>> '{}')::float8)::numeric, 4) AS avg_v
    FROM rc9_ticks t
    CROSS JOIN LATERAL jsonb_each(t.metrics) AS m(key, value)
    LEFT JOIN rc9_channels c ON c.channel_id = t.channel_id AND c.metric_key = m.key
    WHERE t.ts >= DATE '2023-02-10' AND t.ts <= DATE '2023-03-10'
    GROUP BY 1, 2
$$, a.attr)) p
ORDER BY 1;

-- 4. Split overlapping daily cubes (zone_code vs band_id) with narrow cube present
DROP INDEX rc9_map_wide;
CREATE INDEX rc9_map_zone ON rc9_ticks
    USING sift_preagg (device_id, date_trunc('day', ts::timestamp), channel_id, zone_code)
    WITH (base = 'rc9_ticks_col', unnest = 'metrics.*', measures = 'avg(value), count(value)', granularity = 'granule');
CREATE INDEX rc9_map_band ON rc9_ticks
    USING sift_preagg (device_id, date_trunc('day', ts::timestamp), channel_id, band_id)
    WITH (base = 'rc9_ticks_col', unnest = 'metrics.*', measures = 'avg(value), count(value)', granularity = 'granule');

SELECT a.attr, p.*
FROM (VALUES ('device_id'), ('zone_code'), ('band_id'), ('slot_id')) a(attr)
CROSS JOIN LATERAL pg_temp.check_map(format($$
    SELECT t.%I, c.label, count(*) AS n,
           round(avg((m.value #>> '{}')::float8)::numeric, 4) AS avg_v
    FROM rc9_ticks t
    CROSS JOIN LATERAL jsonb_each(t.metrics) AS m(key, value)
    LEFT JOIN rc9_channels c ON c.channel_id = t.channel_id AND c.metric_key = m.key
    WHERE t.ts >= DATE '2023-02-10' AND t.ts <= DATE '2023-03-10'
    GROUP BY 1, 2
$$, a.attr)) p
ORDER BY 1;

-- 5. Two-level aggregate: narrow vs wide daily cube with integer grouping key
CREATE FUNCTION pg_temp.check_two(q text)
RETURNS TABLE (preagg int, scanned int, parity boolean)
LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    n jsonb;
    ig jsonb;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) ' || q INTO j;
    n := jsonb_path_query_first(j, 'lax $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
    ig := jsonb_path_query_first(n, 'lax $.** ? (@."Custom Plan Provider" == "Sift Aggregate")') -> 'Sift' -> 'Granules';
    preagg := COALESCE((n ->> 'Pre-Aggregated Granules')::int, 0);
    scanned := COALESCE((ig ->> 'Scanned')::int, 0);
    EXECUTE 'CREATE TEMP TABLE _acc AS ' || q;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL enable_seqscan = on;
    EXECUTE 'CREATE TEMP TABLE _ref AS ' || q;
    SELECT NOT EXISTS (
        (TABLE _acc EXCEPT ALL TABLE _ref)
        UNION ALL
        (TABLE _ref EXCEPT ALL TABLE _acc)
    ) AND EXISTS (TABLE _ref) INTO parity;
    DROP TABLE _acc, _ref;
    RETURN NEXT;
END $$;

SELECT * FROM pg_temp.check_two($$
    WITH per_tick AS (
        SELECT t.id, t.device_id, t.band_id, s.k1, avg(s.val) AS v, count(s.val) AS n
        FROM rc9_ticks t, LATERAL jsonb_to_recordset(t.samples) AS s(k1 text, val float8)
        WHERE s.val IS NOT NULL
        GROUP BY 1, 2, 3, 4
    )
    SELECT device_id, band_id, k1, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS cnt
    FROM per_tick
    GROUP BY 1, 2, 3
$$);

DROP FUNCTION pg_temp.check_map(text), pg_temp.check_two(text);
DROP TABLE rc9_windows, rc9_ticks, rc9_channels;
RESET sift.test_limits;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET sift.async_maintenance;
RESET jit;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
