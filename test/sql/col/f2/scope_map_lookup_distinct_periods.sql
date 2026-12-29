-- Sift Scope Summary unlock for map_each (jsonb_each) + deferred lookup +
-- count(DISTINCT member_id) with compact entity_month + 2-period UNION ALL +
-- member/dim joins, including sibling array path on base sift_col and
-- multi-period dim_compose (nperiods > 0 && ndim_joins > 0).
\pset format unaligned
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE smldp_entities (
    id int PRIMARY KEY,
    zone_code text NOT NULL
);

CREATE TABLE smldp_channels (
    id int PRIMARY KEY,
    ch_label text NOT NULL
);

CREATE TABLE smldp_buckets (
    bucket_id int NOT NULL,
    member_id int NOT NULL,
    removed_at timestamp
);
CREATE UNIQUE INDEX smldp_buckets_active_idx
    ON smldp_buckets (bucket_id, member_id)
    WHERE removed_at IS NULL;

-- Intentionally without a unique index: runtime uniqueness check in deferred
-- lookup accepts unique rows and falls back cleanly on duplicate keys.
CREATE TABLE smldp_metric_map (
    channel_id int NOT NULL,
    raw_key text NOT NULL,
    grp_name text NOT NULL,
    sub_name text
);

CREATE TABLE smldp_events (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    channel_id int NOT NULL,
    event_date date NOT NULL,
    removed_at timestamp,
    metrics jsonb NOT NULL,
    items jsonb NOT NULL
);

INSERT INTO smldp_entities (id, zone_code)
SELECT g, 'Z' || (g % 4) FROM generate_series(1, 100) g;

INSERT INTO smldp_channels (id, ch_label) VALUES (1, 'web'), (2, 'app');

INSERT INTO smldp_buckets (bucket_id, member_id, removed_at)
SELECT 10 + (g % 2), g, NULL FROM generate_series(1, 100) g;

INSERT INTO smldp_metric_map (channel_id, raw_key, grp_name, sub_name) VALUES
    (1, 'm0', 'G0', NULL),
    (1, 'm1', 'G1', 'S1'),
    (2, 'm0', 'G0', NULL),
    (2, 'm1', 'G1', 'S1');

-- 10,000 rows across 100 members x 2 months = 200 entity-months (50 rows/slot < 64).
INSERT INTO smldp_events (id, member_id, channel_id, event_date, removed_at, metrics, items)
SELECT
    g,
    1 + (g % 100),
    1 + ((g / 2) % 2),
    CASE WHEN g <= 5000 THEN DATE '2025-11-01' + (g % 30)
         ELSE DATE '2024-11-01' + (g % 30) END,
    NULL,
    jsonb_build_object(
        'm0', round((4.0 + (g % 60) / 10.0)::numeric, 1),
        'm1', round((5.0 + ((g * 3) % 50) / 10.0)::numeric, 1)
    ),
    jsonb_build_array(jsonb_build_object('score', round((6.0 + (g % 30) / 10.0)::numeric, 1)))
FROM generate_series(1, 10000) g;

VACUUM (FREEZE, ANALYZE) smldp_entities, smldp_channels, smldp_buckets, smldp_metric_map, smldp_events;

CREATE INDEX smldp_col ON smldp_events USING sift_col (
    id, member_id, channel_id, event_date, removed_at, metrics, items
) WITH (
    key_order = 'member_id, event_date',
    paths = 'metrics.* float8, items[].score float8',
    preagg = basic
);

CREATE INDEX smldp_preagg ON smldp_events USING sift_preagg (
    member_id, event_date, channel_id
) WITH (
    base = smldp_col,
    unnest = 'metrics.*',
    measures = 'avg(value), count(distinct id), count(distinct member_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
) WHERE removed_at IS NULL;

CREATE INDEX smldp_scope ON smldp_events USING sift_scope (member_id, event_date) WITH (
    base = smldp_col,
    pairs = 'smldp_buckets(member_id, bucket_id) using smldp_buckets_active_idx',
    dims = 'channel_id',
    measures = 'channel_id, metrics.*: [6.0, 8.0]'
) WHERE removed_at IS NULL;

ANALYZE smldp_entities, smldp_channels, smldp_buckets, smldp_metric_map, smldp_events;

SELECT entity_month_raw_bytes > 0 AS has_entity_month
FROM sift.scope_section_sizes('smldp_scope');

CREATE FUNCTION pg_temp.smldp_check(q text, expect_stored boolean)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    p jsonb;
    d1 int;
    d2 int;
    n_summary int;
    stored int;
    raw int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE smldp_want AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE smldp_got AS ' || q INTO j;

    SELECT count(*) INTO d1 FROM (TABLE smldp_want EXCEPT ALL TABLE smldp_got) x;
    SELECT count(*) INTO d2 FROM (TABLE smldp_got EXCEPT ALL TABLE smldp_want) x;
    DROP TABLE smldp_want, smldp_got;

    p := j #> '{0,Plan}';
    n_summary := coalesce((SELECT count(*) FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")') x), 0);
    stored := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') x), 0);
    raw := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Sift"."Granules"."Scanned"') x), 0);

    IF d1 <> 0 OR d2 <> 0 THEN
        RETURN format('DIFF=%s/%s', d1, d2);
    END IF;
    IF expect_stored AND (n_summary = 0 OR stored = 0 OR raw > 0) THEN
        RETURN format('NO_STORED summary=%s stored=%s raw=%s', n_summary, stored, raw);
    END IF;
    IF NOT expect_stored AND stored > 0 THEN
        RETURN format('UNEXPECTED_STORED stored=%s', stored);
    END IF;
    RETURN 'ok';
END $$;

-- 1. 2-period UNION ALL + jsonb_each + non-unique metric_map + count(distinct member_id) + entity dim join
SELECT pg_temp.smldp_check($q$
WITH scoped_events AS NOT MATERIALIZED (
    SELECT e.id, e.member_id, e.channel_id, e.metrics, 'p0'::text AS period, en.zone_code
    FROM smldp_events e
    INNER JOIN smldp_entities en ON en.id = e.member_id
    WHERE e.removed_at IS NULL
      AND e.event_date >= DATE '2025-11-01' AND e.event_date <= DATE '2025-11-30'
      AND e.member_id IN (SELECT member_id FROM smldp_buckets WHERE removed_at IS NULL AND bucket_id IN (10))
    UNION ALL
    SELECT e.id, e.member_id, e.channel_id, e.metrics, 'p1'::text AS period, en.zone_code
    FROM smldp_events e
    INNER JOIN smldp_entities en ON en.id = e.member_id
    WHERE e.removed_at IS NULL
      AND e.event_date >= DATE '2024-11-01' AND e.event_date <= DATE '2024-11-30'
      AND e.member_id IN (SELECT member_id FROM smldp_buckets WHERE removed_at IS NULL AND bucket_id IN (10))
)
SELECT
    se.period,
    se.zone_code,
    coalesce(mm.grp_name, r.key) AS grp,
    mm.sub_name AS sub,
    round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
    count(DISTINCT se.id) AS ev_cnt,
    count(DISTINCT se.member_id) AS mem_cnt,
    count(DISTINCT se.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt
FROM scoped_events se
CROSS JOIN LATERAL jsonb_each(se.metrics) AS r(key, value)
LEFT JOIN smldp_metric_map mm ON mm.channel_id = se.channel_id AND mm.raw_key = r.key
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2, 3, 4
$q$, true) AS map_lookup_distinct_2p;

-- 2. Multi-period dim_compose (nperiods > 0 && ndim_joins > 0) plain
SELECT pg_temp.smldp_check($q$
SELECT p.slot, ch.ch_label, count(*) AS cnt
FROM smldp_events e
JOIN (VALUES ('p0', DATE '2025-11-01', DATE '2025-11-30'),
             ('p1', DATE '2024-11-01', DATE '2024-11-30')) p(slot, s, f)
  ON e.event_date >= p.s AND e.event_date <= p.f
JOIN smldp_channels ch ON ch.id = e.channel_id
WHERE e.removed_at IS NULL
  AND e.member_id IN (SELECT member_id FROM smldp_buckets WHERE removed_at IS NULL AND bucket_id = 10)
GROUP BY 1, 2
ORDER BY 1, 2
$q$, true) AS dim_compose_2p;

-- 3. Multi-period dim_compose + map_each
SELECT pg_temp.smldp_check($q$
SELECT p.slot, ch.ch_label, r.key,
       round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
       count(*) AS cnt
FROM smldp_events e
JOIN (VALUES ('p0', DATE '2025-11-01', DATE '2025-11-30'),
             ('p1', DATE '2024-11-01', DATE '2024-11-30')) p(slot, s, f)
  ON e.event_date >= p.s AND e.event_date <= p.f
JOIN smldp_channels ch ON ch.id = e.channel_id
CROSS JOIN LATERAL jsonb_each(e.metrics) AS r(key, value)
WHERE e.removed_at IS NULL
  AND e.member_id IN (SELECT member_id FROM smldp_buckets WHERE removed_at IS NULL AND bucket_id = 10)
GROUP BY 1, 2, 3
ORDER BY 1, 2, 3
$q$, true) AS dim_compose_map_2p;

-- 4. Duplicate key in non-unique lookup triggers clean runtime fallback with exact parity
INSERT INTO smldp_metric_map (channel_id, raw_key, grp_name, sub_name) VALUES (1, 'm0', 'G0_DUP', NULL);
SELECT pg_temp.smldp_check($q$
SELECT coalesce(mm.grp_name, r.key) AS grp, count(*) AS cnt
FROM smldp_events e
CROSS JOIN LATERAL jsonb_each(e.metrics) AS r(key, value)
LEFT JOIN smldp_metric_map mm ON mm.channel_id = e.channel_id AND mm.raw_key = r.key
WHERE e.removed_at IS NULL
  AND e.event_date >= DATE '2025-11-01' AND e.event_date <= DATE '2025-11-30'
  AND e.member_id IN (SELECT member_id FROM smldp_buckets WHERE removed_at IS NULL AND bucket_id = 10)
GROUP BY 1
ORDER BY 1
$q$, false) AS nonuniq_dup_fallback;

DROP TABLE smldp_events, smldp_metric_map, smldp_buckets, smldp_channels, smldp_entities;
DROP EXTENSION pg_sift;
