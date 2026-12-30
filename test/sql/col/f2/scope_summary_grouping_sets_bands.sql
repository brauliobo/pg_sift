-- Sift Scope Summary unlock for GROUPING SETS over bin_band (buckets) +
-- count(*) + count(DISTINCT member_id) + avg(val) across 1 and 2 periods.
\pset format unaligned
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE gsb_pairs (
    grp_id int NOT NULL,
    member_id int NOT NULL,
    removed_at timestamp
);
CREATE UNIQUE INDEX gsb_pairs_active_idx
    ON gsb_pairs (grp_id, member_id)
    WHERE removed_at IS NULL;

CREATE TABLE gsb_facts (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    event_date date NOT NULL,
    removed_at timestamp,
    metrics jsonb NOT NULL
);

INSERT INTO gsb_pairs (grp_id, member_id, removed_at)
SELECT CASE WHEN g <= 25 THEN 10 ELSE 20 END, g, NULL
FROM generate_series(1, 50) g;

-- 4,000 rows across 50 members x 2 months = 100 entity-months (40 rows/slot).
-- Include NULL val rows (g % 19 = 0) and exact cut values (6.0, 8.0) so all 6
-- bin_band bits (5 bins + nnull) are exercised.
INSERT INTO gsb_facts (id, member_id, event_date, removed_at, metrics)
SELECT
    g,
    1 + (g % 50),
    CASE WHEN g <= 2000 THEN DATE '2025-11-01' + (g % 30)
         ELSE DATE '2024-11-01' + (g % 30) END,
    NULL,
    CASE WHEN g % 19 = 0 THEN '{}'::jsonb
         ELSE jsonb_build_object('val', round((4.0 + (g % 61) / 10.0)::numeric, 1)) END
FROM generate_series(1, 4000) g;

VACUUM (FREEZE, ANALYZE) gsb_pairs, gsb_facts;

CREATE INDEX gsb_col ON gsb_facts USING sift_col (
    id, member_id, event_date, removed_at, metrics
) WITH (
    key_order = 'member_id, event_date',
    paths = 'metrics.* float8'
);

CREATE INDEX gsb_scope ON gsb_facts USING sift_scope (member_id, event_date) WITH (
    base = gsb_col,
    pairs = 'gsb_pairs(member_id, grp_id) using gsb_pairs_active_idx',
    measures = 'metrics.*: [6.0, 8.0]'
) WHERE removed_at IS NULL;

ANALYZE gsb_pairs, gsb_facts;

SELECT entity_month_raw_bytes > 0 AS has_entity_month
FROM sift.scope_section_sizes('gsb_scope');

CREATE FUNCTION pg_temp.gsb_check(q text, expect_stored boolean)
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
    EXECUTE 'CREATE TEMP TABLE gsb_want AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE gsb_got AS ' || q INTO j;

    SELECT count(*) INTO d1 FROM (TABLE gsb_want EXCEPT ALL TABLE gsb_got) x;
    SELECT count(*) INTO d2 FROM (TABLE gsb_got EXCEPT ALL TABLE gsb_want) x;
    DROP TABLE gsb_want, gsb_got;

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

-- 1. 1-period ROLLUP(band) with count(*), count(val), filtered bin count
SELECT pg_temp.gsb_check($q$
SELECT
    CASE WHEN (f.metrics->>'val')::float8 >= 8.0 THEN 'hi'
         WHEN (f.metrics->>'val')::float8 >= 6.0 THEN 'mid'
         ELSE 'lo' END AS band,
    count(*) AS cnt,
    count((f.metrics->>'val')::float8) AS nn_cnt,
    count(*) FILTER (WHERE (f.metrics->>'val')::float8 >= 8.0) AS hi_cnt
FROM gsb_facts f
WHERE f.removed_at IS NULL
  AND f.event_date >= DATE '2025-11-01' AND f.event_date <= DATE '2025-11-30'
  AND f.member_id IN (SELECT member_id FROM gsb_pairs WHERE removed_at IS NULL AND grp_id = 10)
GROUP BY ROLLUP(1)
ORDER BY 1 NULLS LAST
$q$, true) AS rollup_band_1p;

-- 2. 1-period GROUPING SETS ((band), ()) with count(*) + count(DISTINCT member_id)
SELECT pg_temp.gsb_check($q$
SELECT
    CASE WHEN (f.metrics->>'val')::float8 >= 8.0 THEN 'hi'
         WHEN (f.metrics->>'val')::float8 >= 6.0 THEN 'mid'
         ELSE 'lo' END AS band,
    count(*) AS cnt,
    count(DISTINCT f.member_id) AS mem_cnt
FROM gsb_facts f
WHERE f.removed_at IS NULL
  AND f.event_date >= DATE '2025-11-01' AND f.event_date <= DATE '2025-11-30'
  AND f.member_id IN (SELECT member_id FROM gsb_pairs WHERE removed_at IS NULL AND grp_id = 10)
GROUP BY GROUPING SETS ((1), ())
ORDER BY 1 NULLS LAST
$q$, true) AS gsets_band_distinct_1p;

-- 3. 2-period CTE UNION ALL + GROUPING SETS ((band, period), (period)) with count(*) + count(DISTINCT member_id)
SELECT pg_temp.gsb_check($q$
WITH arms AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, 'p0'::text AS period,
        CASE WHEN (f.metrics->>'val')::float8 >= 8.0 THEN 'hi'
             WHEN (f.metrics->>'val')::float8 >= 6.0 THEN 'mid'
             ELSE 'lo' END AS band
    FROM gsb_facts f
    WHERE f.removed_at IS NULL
      AND f.event_date >= DATE '2025-11-01' AND f.event_date <= DATE '2025-11-30'
      AND f.member_id IN (SELECT member_id FROM gsb_pairs WHERE removed_at IS NULL AND grp_id = 10)
    UNION ALL
    SELECT f.id, f.member_id, 'p1'::text AS period,
        CASE WHEN (f.metrics->>'val')::float8 >= 8.0 THEN 'hi'
             WHEN (f.metrics->>'val')::float8 >= 6.0 THEN 'mid'
             ELSE 'lo' END AS band
    FROM gsb_facts f
    WHERE f.removed_at IS NULL
      AND f.event_date >= DATE '2024-11-01' AND f.event_date <= DATE '2024-11-30'
      AND f.member_id IN (SELECT member_id FROM gsb_pairs WHERE removed_at IS NULL AND grp_id = 10)
)
SELECT
    coalesce(band, 'all') AS band,
    period,
    count(*) AS cnt,
    count(DISTINCT member_id) AS mem_cnt
FROM arms
GROUP BY GROUPING SETS ((band, period), (period))
ORDER BY 2, 1
$q$, true) AS gsets_band_period_2p;

-- 4. 2-period CTE UNION ALL + GROUPING SETS ((band, period), (period), ()) with count(*) + count(DISTINCT member_id)
SELECT pg_temp.gsb_check($q$
WITH arms AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, 'p0'::text AS period,
        CASE WHEN (f.metrics->>'val')::float8 >= 8.0 THEN 'hi'
             WHEN (f.metrics->>'val')::float8 >= 6.0 THEN 'mid'
             ELSE 'lo' END AS band
    FROM gsb_facts f
    WHERE f.removed_at IS NULL
      AND f.event_date >= DATE '2025-11-01' AND f.event_date <= DATE '2025-11-30'
      AND f.member_id IN (SELECT member_id FROM gsb_pairs WHERE removed_at IS NULL AND grp_id = 10)
    UNION ALL
    SELECT f.id, f.member_id, 'p1'::text AS period,
        CASE WHEN (f.metrics->>'val')::float8 >= 8.0 THEN 'hi'
             WHEN (f.metrics->>'val')::float8 >= 6.0 THEN 'mid'
             ELSE 'lo' END AS band
    FROM gsb_facts f
    WHERE f.removed_at IS NULL
      AND f.event_date >= DATE '2024-11-01' AND f.event_date <= DATE '2024-11-30'
      AND f.member_id IN (SELECT member_id FROM gsb_pairs WHERE removed_at IS NULL AND grp_id = 10)
)
SELECT
    band,
    period,
    count(*) AS cnt,
    count(DISTINCT member_id) AS mem_cnt
FROM arms
GROUP BY GROUPING SETS ((band, period), (period), ())
ORDER BY 2 NULLS LAST, 1 NULLS LAST
$q$, true) AS gsets_band_period_grand_2p;

-- 5. 2-period GROUPING SETS ((period), ()) with count(*), avg(val), count(DISTINCT member_id)
SELECT pg_temp.gsb_check($q$
WITH arms AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, (f.metrics->>'val')::float8 AS val, 'p0'::text AS period
    FROM gsb_facts f
    WHERE f.removed_at IS NULL
      AND f.event_date >= DATE '2025-11-01' AND f.event_date <= DATE '2025-11-30'
      AND f.member_id IN (SELECT member_id FROM gsb_pairs WHERE removed_at IS NULL AND grp_id = 10)
    UNION ALL
    SELECT f.id, f.member_id, (f.metrics->>'val')::float8 AS val, 'p1'::text AS period
    FROM gsb_facts f
    WHERE f.removed_at IS NULL
      AND f.event_date >= DATE '2024-11-01' AND f.event_date <= DATE '2024-11-30'
      AND f.member_id IN (SELECT member_id FROM gsb_pairs WHERE removed_at IS NULL AND grp_id = 10)
)
SELECT
    period,
    count(*) AS cnt,
    round(avg(val)::numeric, 6) AS avg_val,
    count(DISTINCT member_id) AS mem_cnt
FROM arms
GROUP BY GROUPING SETS ((period), ())
ORDER BY 1 NULLS LAST
$q$, true) AS gsets_period_avg_distinct_2p;

-- 6. Empty time window (0 rows) exact GROUPING SETS semantics
SELECT pg_temp.gsb_check($q$
SELECT
    CASE WHEN (f.metrics->>'val')::float8 >= 8.0 THEN 'hi'
         WHEN (f.metrics->>'val')::float8 >= 6.0 THEN 'mid'
         ELSE 'lo' END AS band,
    count(*) AS cnt
FROM gsb_facts f
WHERE f.removed_at IS NULL
  AND f.event_date >= DATE '2026-01-01' AND f.event_date <= DATE '2026-01-31'
  AND f.member_id IN (SELECT member_id FROM gsb_pairs WHERE removed_at IS NULL AND grp_id = 10)
GROUP BY ROLLUP(1)
ORDER BY 1 NULLS LAST
$q$, true) AS empty_rollup_band;

SELECT pg_temp.gsb_check($q$
WITH arms AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, 'p0'::text AS period,
        CASE WHEN (f.metrics->>'val')::float8 >= 8.0 THEN 'hi'
             WHEN (f.metrics->>'val')::float8 >= 6.0 THEN 'mid'
             ELSE 'lo' END AS band
    FROM gsb_facts f
    WHERE f.removed_at IS NULL
      AND f.event_date >= DATE '2026-01-01' AND f.event_date <= DATE '2026-01-31'
      AND f.member_id IN (SELECT member_id FROM gsb_pairs WHERE removed_at IS NULL AND grp_id = 10)
    UNION ALL
    SELECT f.id, f.member_id, 'p1'::text AS period,
        CASE WHEN (f.metrics->>'val')::float8 >= 8.0 THEN 'hi'
             WHEN (f.metrics->>'val')::float8 >= 6.0 THEN 'mid'
             ELSE 'lo' END AS band
    FROM gsb_facts f
    WHERE f.removed_at IS NULL
      AND f.event_date >= DATE '2026-02-01' AND f.event_date <= DATE '2026-02-28'
      AND f.member_id IN (SELECT member_id FROM gsb_pairs WHERE removed_at IS NULL AND grp_id = 10)
)
SELECT band, period, count(*) AS cnt
FROM arms
GROUP BY GROUPING SETS ((band, period), (period))
ORDER BY 2 NULLS LAST, 1 NULLS LAST
$q$, true) AS empty_gsets_band_period;

SELECT pg_temp.gsb_check($q$
WITH arms AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, 'p0'::text AS period,
        CASE WHEN (f.metrics->>'val')::float8 >= 8.0 THEN 'hi'
             WHEN (f.metrics->>'val')::float8 >= 6.0 THEN 'mid'
             ELSE 'lo' END AS band
    FROM gsb_facts f
    WHERE f.removed_at IS NULL
      AND f.event_date >= DATE '2026-01-01' AND f.event_date <= DATE '2026-01-31'
      AND f.member_id IN (SELECT member_id FROM gsb_pairs WHERE removed_at IS NULL AND grp_id = 10)
    UNION ALL
    SELECT f.id, f.member_id, 'p1'::text AS period,
        CASE WHEN (f.metrics->>'val')::float8 >= 8.0 THEN 'hi'
             WHEN (f.metrics->>'val')::float8 >= 6.0 THEN 'mid'
             ELSE 'lo' END AS band
    FROM gsb_facts f
    WHERE f.removed_at IS NULL
      AND f.event_date >= DATE '2026-02-01' AND f.event_date <= DATE '2026-02-28'
      AND f.member_id IN (SELECT member_id FROM gsb_pairs WHERE removed_at IS NULL AND grp_id = 10)
)
SELECT band, period, count(*) AS cnt
FROM arms
GROUP BY GROUPING SETS ((band, period), (period), ())
ORDER BY 2 NULLS LAST, 1 NULLS LAST
$q$, true) AS empty_gsets_band_period_grand;

-- 7. Safety: ROLLUP(band) with avg(val) declines Sift Scope Summary cleanly (bin_n has counts only)
SELECT pg_temp.gsb_check($q$
SELECT
    CASE WHEN (f.metrics->>'val')::float8 >= 8.0 THEN 'hi'
         WHEN (f.metrics->>'val')::float8 >= 6.0 THEN 'mid'
         ELSE 'lo' END AS band,
    count(*) AS cnt,
    round(avg((f.metrics->>'val')::float8)::numeric, 6) AS avg_val
FROM gsb_facts f
WHERE f.removed_at IS NULL
  AND f.event_date >= DATE '2025-11-01' AND f.event_date <= DATE '2025-11-30'
  AND f.member_id IN (SELECT member_id FROM gsb_pairs WHERE removed_at IS NULL AND grp_id = 10)
GROUP BY ROLLUP(1)
ORDER BY 1 NULLS LAST
$q$, false) AS rollup_band_avg_declines;

DROP TABLE gsb_facts, gsb_pairs;
DROP EXTENSION pg_sift;
