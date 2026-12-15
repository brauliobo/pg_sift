\pset format unaligned
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TEMP TABLE device_bands (
    device_id int NOT NULL,
    band_id int NOT NULL,
    deleted_at timestamptz,
    PRIMARY KEY (device_id, band_id)
);
CREATE UNIQUE INDEX device_bands_active ON device_bands (device_id, band_id) WHERE deleted_at IS NULL;
INSERT INTO device_bands (device_id, band_id) VALUES
    (1, 10), (2, 10), (3, 10), (4, 10), (5, 10), (6, 10),
    (5, 20), (6, 20), (7, 20);

CREATE TEMP TABLE telemetry (
    tick_id int PRIMARY KEY,
    device_id int NOT NULL,
    channel_id int NOT NULL,
    tick_date date NOT NULL,
    deleted_at timestamptz,
    metrics jsonb NOT NULL
);

-- Synthetic telemetry with controlled NULLs across leading/interior/trailing partial edges:
--   device 1: always has amp and hz
--   device 2: hz only in 2024-01-20 (leading edge of Q1 2024)
--   device 3: hz only in 2024-02-15 (interior whole month of Q1 2024)
--   device 4: hz only in 2024-03-05 (trailing edge of clipped Q1 2024)
--   device 5: hz only in 2024-03-25 (outside clipped Q1 2024 [Jan 15..Mar 10], inside full Q1)
--   device 6: hz always NULL (negative trap)
--   soft-deleted rows (deleted_at IS NOT NULL) for device 6 with hz present (must be excluded)
INSERT INTO telemetry
SELECT
    i,
    d,
    1 + (i % 3),
    dt,
    NULL,
    jsonb_build_object('amp', 10.0 + (i % 15)) ||
    CASE
        WHEN d = 1 THEN jsonb_build_object('hz', 50.0 + (i % 20))
        WHEN d = 2 AND dt = DATE '2024-01-20' THEN jsonb_build_object('hz', 55.0)
        WHEN d = 3 AND dt = DATE '2024-02-15' THEN jsonb_build_object('hz', 60.0)
        WHEN d = 4 AND dt = DATE '2024-03-05' THEN jsonb_build_object('hz', 65.0)
        WHEN d = 5 AND dt = DATE '2024-03-25' THEN jsonb_build_object('hz', 70.0)
        ELSE '{}'::jsonb
    END
FROM (
    SELECT i,
           1 + (i % 7) AS d,
           (ARRAY[
               DATE '2023-08-10', DATE '2023-11-15',
               DATE '2024-01-05', DATE '2024-01-20',
               DATE '2024-02-15', DATE '2024-03-05',
               DATE '2024-03-25', DATE '2024-05-10',
               DATE '2024-08-10', DATE '2024-11-15'
           ])[1 + ((i / 7) % 10)] AS dt
    FROM generate_series(1, 5600) i
) s
UNION ALL
SELECT 9001, 6, 1, DATE '2024-01-20', TIMESTAMPTZ '2025-01-01 00:00:00Z', '{"amp":12.0,"hz":99.0}'::jsonb
UNION ALL
SELECT 9002, 6, 1, DATE '2024-02-15', TIMESTAMPTZ '2025-01-01 00:00:00Z', '{"amp":12.0,"hz":99.0}'::jsonb;

VACUUM (FREEZE, ANALYZE) device_bands, telemetry;

CREATE INDEX device_bands_col ON device_bands USING sift_col (device_id, band_id, deleted_at)
WITH (track_changes = 'ctid');
CREATE INDEX telemetry_col ON telemetry USING sift_col (tick_id, device_id, channel_id, tick_date, deleted_at, metrics)
WITH (key_order = 'device_id, tick_date', paths = 'metrics.* float8', track_changes = 'ctid');
CREATE INDEX telemetry_band_scope ON telemetry USING sift_scope (device_id, tick_date)
WITH (pairs = 'device_bands(device_id, band_id) using device_bands_active', measures = 'metrics.*: [12, 18]')
WHERE deleted_at IS NULL;

CREATE FUNCTION pg_temp.check_cond_dist(label text, q text, want_stored boolean)
RETURNS TABLE (case_label text, stored boolean, fact_scan boolean, fallback text, exact boolean)
LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    n_stored int;
    n_fallback int;
BEGIN
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE fast AS ' || q INTO j;
    SELECT count(*) FILTER (WHERE node->>'Scope Source' = 'Stored summary'),
           count(*) FILTER (WHERE node ? 'Scope Fallback')
    INTO n_stored, n_fallback
    FROM jsonb_path_query(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary" && @."Actual Loops" > 0)') AS node;
    stored := n_stored > 0 AND n_fallback = 0;
    fallback := coalesce(jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary" && @."Actual Loops" > 0 && exists(@."Scope Fallback"))')->>'Scope Fallback', '');
    fact_scan := jsonb_path_exists(j, 'strict $.** ? (@."Relation Name" == "telemetry" && @."Actual Loops" > 0)');

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE native AS ' || q INTO j;
    IF jsonb_path_exists(j, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift")') THEN
        RAISE EXCEPTION '%: native reference used Sift', label;
    END IF;
    SELECT EXISTS (TABLE native) AND NOT EXISTS (
        (TABLE native EXCEPT ALL TABLE fast) UNION ALL (TABLE fast EXCEPT ALL TABLE native)
    ) INTO exact;
    IF NOT exact THEN
        RAISE EXCEPTION '%: EXCEPT ALL mismatch against native PG', label;
    END IF;
    IF want_stored AND (NOT stored OR fact_scan) THEN
        RAISE EXCEPTION '%: expected Stored summary without fact scan (stored=%, fact_scan=%, fallback=%)', label, stored, fact_scan, fallback;
    END IF;
    IF NOT want_stored AND stored THEN
        RAISE EXCEPTION '%: negative control unexpectedly used Stored summary', label;
    END IF;
    DROP TABLE fast, native;
    case_label := label;
    RETURN NEXT;
END $$;

-- 1. Aligned quarter & year (FILTER vs CASE)
SELECT * FROM pg_temp.check_cond_dist('aligned_q_filter', $q$
    SELECT date_trunc('quarter', tick_date::timestamp)::date AS bucket,
           count(DISTINCT device_id) FILTER (WHERE (metrics->>'hz')::float8 IS NOT NULL) AS seen
    FROM telemetry
    WHERE deleted_at IS NULL AND tick_date BETWEEN '2024-01-01' AND '2024-12-31'
      AND device_id IN (SELECT device_id FROM device_bands WHERE deleted_at IS NULL AND band_id = 10)
    GROUP BY 1
$q$, true);

SELECT * FROM pg_temp.check_cond_dist('aligned_q_case', $q$
    SELECT date_trunc('quarter', tick_date::timestamp)::date AS bucket,
           count(DISTINCT CASE WHEN (metrics->>'hz')::float8 IS NOT NULL THEN device_id END) AS seen
    FROM telemetry
    WHERE deleted_at IS NULL AND tick_date BETWEEN '2024-01-01' AND '2024-12-31'
      AND device_id IN (SELECT device_id FROM device_bands WHERE deleted_at IS NULL AND band_id = 10)
    GROUP BY 1
$q$, true);

-- 2. Leading + interior + trailing edges inside Q1 2024 (Jan 15..Mar 10 -> devices 1,2,3,4 = 4, excludes 5 & soft-deleted 6)
SELECT * FROM pg_temp.check_cond_dist('clipped_q_both_edges_filter', $q$
    SELECT date_trunc('quarter', tick_date::timestamp)::date AS bucket,
           count(DISTINCT device_id) FILTER (WHERE (metrics->>'hz')::float8 IS NOT NULL) AS seen
    FROM telemetry
    WHERE deleted_at IS NULL AND tick_date BETWEEN '2024-01-15' AND '2024-03-10'
      AND device_id IN (SELECT device_id FROM device_bands WHERE deleted_at IS NULL AND band_id = 10)
    GROUP BY 1
$q$, true);

SELECT * FROM pg_temp.check_cond_dist('clipped_q_both_edges_case', $q$
    SELECT date_trunc('quarter', tick_date::timestamp)::date AS bucket,
           count(DISTINCT CASE WHEN (metrics->>'hz')::float8 IS NOT NULL THEN device_id ELSE NULL END) AS seen
    FROM telemetry
    WHERE deleted_at IS NULL AND tick_date BETWEEN '2024-01-15' AND '2024-03-10'
      AND device_id IN (SELECT device_id FROM device_bands WHERE deleted_at IS NULL AND band_id = 10)
    GROUP BY 1
$q$, true);

-- 3. Partial year + ungrouped partial window + partial month
SELECT * FROM pg_temp.check_cond_dist('clipped_year_edges', $q$
    SELECT date_trunc('year', tick_date::timestamp)::date AS bucket,
           count(DISTINCT device_id) FILTER (WHERE (metrics->>'hz')::float8 IS NOT NULL) AS seen
    FROM telemetry
    WHERE deleted_at IS NULL AND tick_date BETWEEN '2024-01-15' AND '2024-03-10'
      AND device_id IN (SELECT device_id FROM device_bands WHERE deleted_at IS NULL AND band_id = 10)
    GROUP BY 1
$q$, true);

SELECT * FROM pg_temp.check_cond_dist('clipped_ungrouped_edges', $q$
    SELECT count(DISTINCT device_id) FILTER (WHERE (metrics->>'hz')::float8 IS NOT NULL) AS seen
    FROM telemetry
    WHERE deleted_at IS NULL AND tick_date BETWEEN '2024-01-15' AND '2024-03-10'
      AND device_id IN (SELECT device_id FROM device_bands WHERE deleted_at IS NULL AND band_id = 10)
$q$, true);

SELECT * FROM pg_temp.check_cond_dist('clipped_month_edge', $q$
    SELECT date_trunc('month', tick_date::timestamp)::date AS bucket,
           count(DISTINCT device_id) FILTER (WHERE (metrics->>'hz')::float8 IS NOT NULL) AS seen
    FROM telemetry
    WHERE deleted_at IS NULL AND tick_date BETWEEN '2024-01-15' AND '2024-03-10'
      AND device_id IN (SELECT device_id FROM device_bands WHERE deleted_at IS NULL AND band_id = 10)
    GROUP BY 1
$q$, true);

-- 4. Shifted & overlapping multi-period UNION ALL (YoY partial quarters & overlapping windows)
SELECT * FROM pg_temp.check_cond_dist('shifted_yoy_partial_q', $q$
    SELECT 'cur' AS period,
           date_trunc('quarter', tick_date::timestamp)::date AS bucket,
           count(DISTINCT device_id) FILTER (WHERE (metrics->>'hz')::float8 IS NOT NULL) AS seen
    FROM telemetry
    WHERE deleted_at IS NULL AND tick_date BETWEEN '2024-01-15' AND '2024-06-30'
      AND device_id IN (SELECT device_id FROM device_bands WHERE deleted_at IS NULL AND band_id = 10)
    GROUP BY 2
    UNION ALL
    SELECT 'prev' AS period,
           (date_trunc('quarter', tick_date::timestamp)::date + INTERVAL '1 year')::date AS bucket,
           count(DISTINCT device_id) FILTER (WHERE (metrics->>'hz')::float8 IS NOT NULL) AS seen
    FROM telemetry
    WHERE deleted_at IS NULL AND tick_date BETWEEN '2023-07-01' AND '2023-12-15'
      AND device_id IN (SELECT device_id FROM device_bands WHERE deleted_at IS NULL AND band_id = 10)
    GROUP BY 2
$q$, true);

SELECT * FROM pg_temp.check_cond_dist('overlapping_partial_periods', $q$
    SELECT 'win_a' AS period,
           date_trunc('quarter', tick_date::timestamp)::date AS bucket,
           count(DISTINCT device_id) FILTER (WHERE (metrics->>'hz')::float8 IS NOT NULL) AS seen
    FROM telemetry
    WHERE deleted_at IS NULL AND tick_date BETWEEN '2024-01-15' AND '2024-03-10'
      AND device_id IN (SELECT device_id FROM device_bands WHERE deleted_at IS NULL AND band_id = 10)
    GROUP BY 2
    UNION ALL
    SELECT 'win_b' AS period,
           date_trunc('quarter', tick_date::timestamp)::date AS bucket,
           count(DISTINCT device_id) FILTER (WHERE (metrics->>'hz')::float8 IS NOT NULL) AS seen
    FROM telemetry
    WHERE deleted_at IS NULL AND tick_date BETWEEN '2024-02-01' AND '2024-05-15'
      AND device_id IN (SELECT device_id FROM device_bands WHERE deleted_at IS NULL AND band_id = 10)
    GROUP BY 2
$q$, true);

-- 5. Negative control: live DML after build preserves exact visibility & falls back cleanly
INSERT INTO telemetry VALUES (9999, 6, 1, DATE '2024-02-20', NULL, '{"amp":15.0,"hz":88.0}'::jsonb);
SELECT * FROM pg_temp.check_cond_dist('dirty_live_insert_exact_fallback', $q$
    SELECT date_trunc('quarter', tick_date::timestamp)::date AS bucket,
           count(DISTINCT device_id) FILTER (WHERE (metrics->>'hz')::float8 IS NOT NULL) AS seen
    FROM telemetry
    WHERE deleted_at IS NULL AND tick_date BETWEEN '2024-01-15' AND '2024-03-10'
      AND device_id IN (SELECT device_id FROM device_bands WHERE deleted_at IS NULL AND band_id = 10)
    GROUP BY 1
$q$, false);

DROP FUNCTION pg_temp.check_cond_dist(text, text, boolean);
DROP TABLE telemetry, device_bands;
RESET sift.async_maintenance;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET TimeZone;
RESET client_min_messages;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET jit;
\pset format aligned
