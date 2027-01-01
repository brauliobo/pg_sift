-- Wave 10 Lane w10-a1 (Track A P0 Core: A1, A2, A3, A5).
-- Covers:
--   A1: coverage-first preagg selection (narrow vs wide on mixed attr_a)
--   A2: day/week/month/quarter/year calendar grouping on daily preagg
--   A3: partial-month filter + month grouping and raw daily grouping on daily preagg
--   A5: multi-granule granularity='part' unrestricted, routed, dim-filtered, partial-date
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=512';
SET max_parallel_workers_per_gather = 0;

CREATE TEMP TABLE w10_items (
    id         int4 PRIMARY KEY,
    cat_id     int4 NOT NULL,
    attr_a     int4 NOT NULL,
    ts         date NOT NULL,
    kv_map     jsonb NOT NULL,
    entries    jsonb NOT NULL CHECK (jsonb_typeof(entries) = 'array'),
    deleted_at timestamptz
);

INSERT INTO w10_items
SELECT g,
       (g % 4) + 1,
       (g % 5) + 1,
       DATE '2025-01-01' + (g % 90),
       jsonb_build_object('m1', ((g % 10) + 1)::float8, 'm2', (((g * 3) % 10) + 1)::float8),
       jsonb_build_array(
           jsonb_build_object('k1', 'a' || ((g % 3) + 1), 'val', ((g % 10) + 1)::float8)
       ),
       NULL
FROM generate_series(1, 2048) g;

CREATE INDEX w10_items_col ON w10_items USING sift_col (id, cat_id, attr_a, ts, kv_map, entries, deleted_at)
    WITH (
        key_order = 'cat_id, ts',
        paths = 'kv_map.* float8, entries[]{k1 astext, val float8}',
        preagg = 'off'
    );

-- Narrow preagg (smaller, no attr_a) vs Wide preagg (larger, includes attr_a),
-- both daily and granularity='part' over the 4-granule part.
CREATE INDEX w10_kv_narrow ON w10_items
    USING sift_preagg (cat_id, date_trunc('day', ts::timestamp))
    WITH (
        base        = 'w10_items_col',
        unnest      = 'kv_map.*',
        measures    = 'avg(value), count(value)',
        granularity = 'part'
    )
    WHERE deleted_at IS NULL;

CREATE INDEX w10_kv_wide ON w10_items
    USING sift_preagg (cat_id, attr_a, date_trunc('day', ts::timestamp))
    WITH (
        base        = 'w10_items_col',
        unnest      = 'kv_map.*',
        measures    = 'avg(value), count(value)',
        granularity = 'part'
    )
    WHERE deleted_at IS NULL;

CREATE INDEX w10_entries_narrow ON w10_items
    USING sift_preagg (cat_id, date_trunc('day', ts::timestamp))
    WITH (
        base        = 'w10_items_col',
        unnest      = 'entries',
        dims        = 'k1',
        measures    = 'avg(val), count(val), per_fact',
        granularity = 'part'
    )
    WHERE deleted_at IS NULL;

CREATE INDEX w10_entries_wide ON w10_items
    USING sift_preagg (cat_id, attr_a, date_trunc('day', ts::timestamp))
    WITH (
        base        = 'w10_items_col',
        unnest      = 'entries',
        dims        = 'k1',
        measures    = 'avg(val), count(val), per_fact',
        granularity = 'part'
    )
    WHERE deleted_at IS NULL;

VACUUM ANALYZE w10_items;

\i test/common/sql/agg/parity_restore.sql

CREATE OR REPLACE FUNCTION pg_temp.map_preagg_ok(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    n jsonb;
    g jsonb;
    preagg int;
    scanned int;
    idx text;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, FORMAT JSON) ' || q INTO j;
    n := jsonb_path_query_first(j, 'lax $.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    g := n -> 'Sift' -> 'Granules';
    preagg := COALESCE((g ->> 'Answered From Stored Aggregates')::int, 0);
    scanned := COALESCE((g ->> 'Scanned')::int, 0);
    idx := COALESCE(n ->> 'Derived Index', 'none');
    RETURN CASE WHEN preagg > 0 AND scanned = 0 THEN 'HIT(' || idx || ',0_SCANNED)'
                ELSE 'MISS(idx=' || idx || ',preagg=' || preagg || ',scanned=' || scanned || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.two_preagg_ok(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    n jsonb;
    inner_g jsonb;
    preagg int;
    arms int;
    scanned int;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, FORMAT JSON) ' || q INTO j;
    n := jsonb_path_query_first(j, 'lax $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
    inner_g := jsonb_path_query_first(n, 'lax $.** ? (@."Custom Plan Provider" == "Sift Aggregate")') -> 'Sift' -> 'Granules';
    preagg := COALESCE((n ->> 'Pre-Aggregated Granules')::int, 0);
    arms := COALESCE((n ->> 'Stored Preaggregate Arms')::int, 0);
    scanned := COALESCE((inner_g ->> 'Scanned')::int, 0);
    RETURN CASE WHEN preagg > 0 AND arms > 0 AND scanned = 0 THEN 'HIT(0_SCANNED)'
                ELSE 'MISS(preagg=' || preagg || ',arms=' || arms || ',scanned=' || scanned || ')' END;
END $$;

-- ============================================================================
-- A1: Narrow vs wide preagg on mixed attr_a values -> wider index hits, 0 scanned
-- ============================================================================
SELECT pg_temp.check_parity($$
    SELECT f.cat_id, kv.key, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS avg_v, count(*) AS cnt
    FROM w10_items f, LATERAL jsonb_each(f.kv_map) AS kv(key, value)
    WHERE f.deleted_at IS NULL AND f.attr_a = 2
    GROUP BY 1, 2 ORDER BY 1, 2
$$) AS a1_map_parity,
pg_temp.map_preagg_ok($$
    SELECT f.cat_id, kv.key, avg((kv.value #>> '{}')::float8) AS avg_v, count(*) AS cnt
    FROM w10_items f, LATERAL jsonb_each(f.kv_map) AS kv(key, value)
    WHERE f.deleted_at IS NULL AND f.attr_a = 2
    GROUP BY 1, 2
$$) AS a1_map_plan;

SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, f.cat_id, it.k1, avg(it.val) AS v, count(it.val) AS n
        FROM w10_items f, LATERAL jsonb_to_recordset(f.entries) AS it(k1 text, val float8)
        WHERE f.deleted_at IS NULL AND f.attr_a = 2 AND it.val IS NOT NULL
        GROUP BY 1, 2, 3
    )
    SELECT cat_id, k1, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS cnt
    FROM per_fact GROUP BY 1, 2 ORDER BY 1, 2
$$) AS a1_two_parity,
pg_temp.two_preagg_ok($$
    WITH per_fact AS (
        SELECT f.id, f.cat_id, it.k1, avg(it.val) AS v, count(it.val) AS n
        FROM w10_items f, LATERAL jsonb_to_recordset(f.entries) AS it(k1 text, val float8)
        WHERE f.deleted_at IS NULL AND f.attr_a = 2 AND it.val IS NOT NULL
        GROUP BY 1, 2, 3
    )
    SELECT cat_id, k1, avg(v) AS avg_v, sum(n) AS total_n, count(*) AS cnt
    FROM per_fact GROUP BY 1, 2
$$) AS a1_two_plan;

-- ============================================================================
-- A2: Grouping across day, week, month, quarter, year on daily preagg
-- ============================================================================
SELECT g AS grain,
       pg_temp.check_parity(format($$
           SELECT date_trunc(%L, f.ts)::date AS dt, kv.key,
                  round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS avg_v, count(*) AS cnt
           FROM w10_items f, LATERAL jsonb_each(f.kv_map) AS kv(key, value)
           WHERE f.deleted_at IS NULL
           GROUP BY 1, 2 ORDER BY 1, 2
       $$, g)) AS map_parity,
       pg_temp.map_preagg_ok(format($$
           SELECT date_trunc(%L, f.ts)::date AS dt, kv.key,
                  avg((kv.value #>> '{}')::float8) AS avg_v, count(*) AS cnt
           FROM w10_items f, LATERAL jsonb_each(f.kv_map) AS kv(key, value)
           WHERE f.deleted_at IS NULL
           GROUP BY 1, 2
       $$, g)) AS map_plan,
       pg_temp.check_parity(format($$
           WITH per_fact AS (
               SELECT f.id, date_trunc(%L, f.ts)::date AS dt, it.k1, avg(it.val) AS v, count(it.val) AS n
               FROM w10_items f, LATERAL jsonb_to_recordset(f.entries) AS it(k1 text, val float8)
               WHERE f.deleted_at IS NULL AND it.val IS NOT NULL
               GROUP BY 1, 2, 3
           )
           SELECT dt, k1, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS cnt
           FROM per_fact GROUP BY 1, 2 ORDER BY 1, 2
       $$, g)) AS two_parity,
       pg_temp.two_preagg_ok(format($$
           WITH per_fact AS (
               SELECT f.id, date_trunc(%L, f.ts)::date AS dt, it.k1, avg(it.val) AS v, count(it.val) AS n
               FROM w10_items f, LATERAL jsonb_to_recordset(f.entries) AS it(k1 text, val float8)
               WHERE f.deleted_at IS NULL AND it.val IS NOT NULL
               GROUP BY 1, 2, 3
           )
           SELECT dt, k1, avg(v) AS avg_v, sum(n) AS total_n, count(*) AS cnt
           FROM per_fact GROUP BY 1, 2
       $$, g)) AS two_plan
FROM unnest(ARRAY['day', 'week', 'month', 'quarter', 'year']) AS g;

-- ============================================================================
-- A3: Month grouping with partial-month filter + raw daily grouping on daily preagg
-- ============================================================================
SELECT pg_temp.check_parity($$
    SELECT date_trunc('month', f.ts)::date AS dt, kv.key,
           round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS avg_v, count(*) AS cnt
    FROM w10_items f, LATERAL jsonb_each(f.kv_map) AS kv(key, value)
    WHERE f.deleted_at IS NULL AND f.ts >= DATE '2025-01-10' AND f.ts <= DATE '2025-02-15'
    GROUP BY 1, 2 ORDER BY 1, 2
$$) AS a3_map_partial_month_parity,
pg_temp.map_preagg_ok($$
    SELECT date_trunc('month', f.ts)::date AS dt, kv.key,
           avg((kv.value #>> '{}')::float8) AS avg_v, count(*) AS cnt
    FROM w10_items f, LATERAL jsonb_each(f.kv_map) AS kv(key, value)
    WHERE f.deleted_at IS NULL AND f.ts >= DATE '2025-01-10' AND f.ts <= DATE '2025-02-15'
    GROUP BY 1, 2
$$) AS a3_map_partial_month_plan;

SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.ts)::date AS dt, it.k1, avg(it.val) AS v, count(it.val) AS n
        FROM w10_items f, LATERAL jsonb_to_recordset(f.entries) AS it(k1 text, val float8)
        WHERE f.deleted_at IS NULL AND f.ts >= DATE '2025-01-10' AND f.ts <= DATE '2025-02-15'
          AND it.val IS NOT NULL
        GROUP BY 1, 2, 3
    )
    SELECT dt, k1, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS cnt
    FROM per_fact GROUP BY 1, 2 ORDER BY 1, 2
$$) AS a3_two_partial_month_parity,
pg_temp.two_preagg_ok($$
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.ts)::date AS dt, it.k1, avg(it.val) AS v, count(it.val) AS n
        FROM w10_items f, LATERAL jsonb_to_recordset(f.entries) AS it(k1 text, val float8)
        WHERE f.deleted_at IS NULL AND f.ts >= DATE '2025-01-10' AND f.ts <= DATE '2025-02-15'
          AND it.val IS NOT NULL
        GROUP BY 1, 2, 3
    )
    SELECT dt, k1, avg(v) AS avg_v, sum(n) AS total_n, count(*) AS cnt
    FROM per_fact GROUP BY 1, 2
$$) AS a3_two_partial_month_plan;

SELECT pg_temp.check_parity($$
    SELECT f.ts, kv.key, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS avg_v, count(*) AS cnt
    FROM w10_items f, LATERAL jsonb_each(f.kv_map) AS kv(key, value)
    WHERE f.deleted_at IS NULL AND f.ts >= DATE '2025-01-10' AND f.ts <= DATE '2025-01-14'
    GROUP BY 1, 2 ORDER BY 1, 2
$$) AS a3_map_raw_day_parity,
pg_temp.map_preagg_ok($$
    SELECT f.ts, kv.key, avg((kv.value #>> '{}')::float8) AS avg_v, count(*) AS cnt
    FROM w10_items f, LATERAL jsonb_each(f.kv_map) AS kv(key, value)
    WHERE f.deleted_at IS NULL AND f.ts >= DATE '2025-01-10' AND f.ts <= DATE '2025-01-14'
    GROUP BY 1, 2
$$) AS a3_map_raw_day_plan;

-- ============================================================================
-- A5: Multi-granule granularity='part' contract:
--     unrestricted, routed (cat_id IN), dim-filtered (attr_a), partial-date
-- ============================================================================
SELECT pg_temp.check_parity($$
    SELECT kv.key, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS avg_v, count(*) AS cnt
    FROM w10_items f, LATERAL jsonb_each(f.kv_map) AS kv(key, value)
    WHERE f.deleted_at IS NULL
    GROUP BY 1 ORDER BY 1
$$) AS a5_unrestricted_parity,
pg_temp.map_preagg_ok($$
    SELECT kv.key, avg((kv.value #>> '{}')::float8) AS avg_v, count(*) AS cnt
    FROM w10_items f, LATERAL jsonb_each(f.kv_map) AS kv(key, value)
    WHERE f.deleted_at IS NULL
    GROUP BY 1
$$) AS a5_unrestricted_plan;

SELECT pg_temp.check_parity($$
    SELECT f.cat_id, kv.key, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS avg_v, count(*) AS cnt
    FROM w10_items f, LATERAL jsonb_each(f.kv_map) AS kv(key, value)
    WHERE f.deleted_at IS NULL AND f.cat_id IN (1, 3)
    GROUP BY 1, 2 ORDER BY 1, 2
$$) AS a5_routed_parity,
pg_temp.map_preagg_ok($$
    SELECT f.cat_id, kv.key, avg((kv.value #>> '{}')::float8) AS avg_v, count(*) AS cnt
    FROM w10_items f, LATERAL jsonb_each(f.kv_map) AS kv(key, value)
    WHERE f.deleted_at IS NULL AND f.cat_id IN (1, 3)
    GROUP BY 1, 2
$$) AS a5_routed_plan;

SELECT pg_temp.check_parity($$
    SELECT f.cat_id, kv.key, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS avg_v, count(*) AS cnt
    FROM w10_items f, LATERAL jsonb_each(f.kv_map) AS kv(key, value)
    WHERE f.deleted_at IS NULL AND f.cat_id IN (1, 3) AND f.attr_a IN (2, 4)
    GROUP BY 1, 2 ORDER BY 1, 2
$$) AS a5_dim_filtered_parity,
pg_temp.map_preagg_ok($$
    SELECT f.cat_id, kv.key, avg((kv.value #>> '{}')::float8) AS avg_v, count(*) AS cnt
    FROM w10_items f, LATERAL jsonb_each(f.kv_map) AS kv(key, value)
    WHERE f.deleted_at IS NULL AND f.cat_id IN (1, 3) AND f.attr_a IN (2, 4)
    GROUP BY 1, 2
$$) AS a5_dim_filtered_plan;

SELECT pg_temp.check_parity($$
    SELECT f.cat_id, kv.key, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS avg_v, count(*) AS cnt
    FROM w10_items f, LATERAL jsonb_each(f.kv_map) AS kv(key, value)
    WHERE f.deleted_at IS NULL AND f.cat_id IN (2, 4)
      AND f.ts >= DATE '2025-01-12' AND f.ts <= DATE '2025-02-18'
    GROUP BY 1, 2 ORDER BY 1, 2
$$) AS a5_partial_date_parity,
pg_temp.map_preagg_ok($$
    SELECT f.cat_id, kv.key, avg((kv.value #>> '{}')::float8) AS avg_v, count(*) AS cnt
    FROM w10_items f, LATERAL jsonb_each(f.kv_map) AS kv(key, value)
    WHERE f.deleted_at IS NULL AND f.cat_id IN (2, 4)
      AND f.ts >= DATE '2025-01-12' AND f.ts <= DATE '2025-02-18'
    GROUP BY 1, 2
$$) AS a5_partial_date_plan;

-- More overlapping periods than one batch holds, joined to the stored cells of a month.
CREATE TEMP TABLE w10_periods AS SELECT g AS id, daterange('2025-01-01', '2025-03-01') AS span FROM generate_series(1, 5000) g;
ANALYZE w10_periods;
CREATE INDEX w10_month ON w10_items USING sift_preagg (cat_id, date_trunc('month', ts::timestamp)) INCLUDE (attr_a);
VACUUM w10_items;
SELECT pg_temp.check_parity($$
    SELECT p.id, count(*) AS cnt, sum(f.attr_a) AS total
    FROM w10_items f JOIN w10_periods p ON f.ts <@ p.span
    GROUP BY 1 ORDER BY 1
$$) AS many_periods_parity;
SELECT pg_temp.map_preagg_ok($$
    SELECT p.id, count(*) AS cnt, sum(f.attr_a) AS total
    FROM w10_items f JOIN w10_periods p ON f.ts <@ p.span
    GROUP BY 1
$$) AS many_periods_plan;

RESET max_parallel_workers_per_gather;
RESET sift.test_limits;
DROP TABLE w10_items, w10_periods;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
