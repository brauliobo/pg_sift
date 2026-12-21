SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname='pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.async_maintenance = off;

-- Synthetic telemetry schema: devices, channels (lookup with collisions & NULL arm),
-- gauge_map (grouped map-key lookup), and frames (spanning ISO year boundary & Mar/Apr month-end).
CREATE TEMP TABLE devices (id int PRIMARY KEY, rev text NOT NULL);
CREATE TEMP TABLE channels (
    id int PRIMARY KEY, rev text, wire text, pin text, band text, lane text,
    UNIQUE (rev, wire, pin)
);
CREATE TEMP TABLE gauge_map (
    bus int NOT NULL, pin text NOT NULL, label text NOT NULL,
    PRIMARY KEY (bus, pin)
);
CREATE TEMP TABLE frames (
    seq int PRIMARY KEY, device int NOT NULL, stamp date NOT NULL, bus int NOT NULL, payload jsonb NOT NULL
);

INSERT INTO devices SELECT i, 'r' || (i % 2) FROM generate_series(1, 6) i;
-- Collisions: (w1,p1) and (w2,p2) both map to (b0,l1) for r0; (w3,p3) maps to NULL band (empty/dropped arm).
INSERT INTO channels VALUES
    (1, 'r0', 'w1', 'p1', 'b0', 'l1'),
    (2, 'r0', 'w2', 'p2', 'b0', 'l1'),
    (3, 'r0', 'w3', 'p3', NULL, 'l3'),
    (4, 'r1', 'w1', 'p1', 'b1', 'l1'),
    (5, 'r1', 'w2', 'p2', 'b1', 'l2'),
    (6, 'r1', 'w3', 'p3', 'b1', 'l2');
INSERT INTO gauge_map VALUES (0, 'g1', 'in'), (0, 'g2', 'out'), (1, 'g1', 'out'), (1, 'g2', 'in');

-- 2011-12-20 .. 2012-04-30 (133 days): crosses ISO year boundary (2011-12-29..2012-01-03),
-- leap Feb 2012, and Mar 30/31 -> Apr 30 month-end collapse.
INSERT INTO frames
SELECT i, 1 + i % 6, DATE '2011-12-20' + (i / 6) % 133, (i / 798) % 2,
       jsonb_build_object(
           'ticks', jsonb_build_array(
               jsonb_build_object('w', 'w' || (1 + i % 3), 'p', 'p' || (1 + i % 3), 'amp', 4 + (i % 15)),
               jsonb_build_object('w', 'w2', 'p', 'p2', 'amp', 2 + (i % 17))
           ),
           'gauges', jsonb_build_object('g1', 1 + (i % 11), 'g2', 3 + (i % 13))
       ) || CASE WHEN i % 11 = 0 THEN '{"direct":true}'::jsonb ELSE '{}'::jsonb END
FROM generate_series(0, 6383) i;

CREATE INDEX devices_log ON devices USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX channels_log ON channels USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX frames_col ON frames USING sift_col (seq, device, stamp, bus, payload)
WITH (key_order = 'device, stamp',
      paths = 'payload.direct astext, payload.ticks[]{w astext, p astext, amp float8}, payload.gauges.* float8',
      buckets = 'payload.ticks[].amp: [6.0, 12.0]',
      preagg = 'off', track_changes = 'seq');
VACUUM (FREEZE, ANALYZE) devices, channels, gauge_map, frames;

CREATE FUNCTION pg_temp.make_list_cube(idx text, grain text, labels text, layout text,
                                       meas text DEFAULT 'avg(amp), count(amp), per_fact',
                                       extra text DEFAULT '')
RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    EXECUTE format($ddl$
        CREATE INDEX %I ON frames USING sift_preagg (device, %s%s)
        WITH (base = 'frames_col', unnest = 'payload.ticks', dims = %L,
              measures = %L, granularity = %L, refresh = 'manual',
              list_lookup = 'device -> devices(id, rev) | channels(rev, wire=w, pin=p) -> (band, lane) where band IS NOT NULL bypass payload.direct')
    $ddl$, idx, grain, extra, labels, meas, layout);
END $$;

CREATE FUNCTION pg_temp.rollup_sql(lo date, hi date, axis text,
                                   binding text DEFAULT 'NOT MATERIALIZED',
                                   extra_agg text DEFAULT '',
                                   shift_lo date DEFAULT NULL, shift_hi date DEFAULT NULL,
                                   shift_expr text DEFAULT NULL)
RETURNS text LANGUAGE sql AS $$
SELECT format($q$
    WITH events AS NOT MATERIALIZED (
        SELECT f.seq, f.device, f.payload, d.rev, %s AS axis
        FROM frames f JOIN devices d ON d.id = f.device
        WHERE f.stamp BETWEEN %L AND %L
        %s
    ), decoded AS %s (
        SELECT e.seq, e.device, e.axis, t.amp,
               CASE WHEN e.payload ? 'direct' THEN t.w ELSE c.band END AS band,
               CASE WHEN e.payload ? 'direct' THEN t.p ELSE c.lane END AS lane
        FROM events e
        CROSS JOIN LATERAL jsonb_to_recordset(e.payload -> 'ticks') t(w text, p text, amp float8)
        LEFT JOIN LATERAL (
            SELECT band, lane FROM channels w
            WHERE w.rev = e.rev AND w.wire = t.w AND w.pin = t.p
              AND w.band IS NOT NULL AND NOT (e.payload ? 'direct')
            LIMIT 1
        ) c ON true
    ), strata AS (
        SELECT seq, device, axis, band, lane, avg(amp) AS v, count(*) AS n%s
        FROM decoded WHERE band IS NOT NULL GROUP BY 1, 2, 3, 4, 5
        UNION ALL
        SELECT seq, device, axis, band, NULL::text, avg(amp), count(*)%s
        FROM decoded WHERE band IS NOT NULL GROUP BY 1, 2, 3, 4
        UNION ALL
        SELECT seq, device, axis, NULL::text, NULL::text, avg(amp), count(*)%s
        FROM decoded GROUP BY 1, 2, 3
    )
    SELECT axis, band, lane, round(avg(v)::numeric, 6) AS mean, sum(n) AS samples, count(*) AS frames%s
    FROM strata GROUP BY 1, 2, 3
$q$,
    axis, lo, hi,
    CASE WHEN shift_lo IS NOT NULL THEN format(
        'UNION ALL SELECT f.seq, f.device, f.payload, d.rev, %s AS axis FROM frames f JOIN devices d ON d.id = f.device WHERE f.stamp BETWEEN %L AND %L',
        shift_expr, shift_lo, shift_hi)
    ELSE '' END,
    binding,
    '', '', '',
    CASE WHEN extra_agg <> '' THEN ', ' || extra_agg || ' AS hi_total' ELSE '' END)
$$;

CREATE FUNCTION pg_temp.check_two(label text, q text, want_arms int,
                                  expect_scanned_zero boolean DEFAULT true,
                                  allow_empty boolean DEFAULT false)
RETURNS TABLE(tag text, parity boolean, arms int, streamed int, scanned int, stored int)
LANGUAGE plpgsql AS $$
DECLARE
    rep jsonb;
    node jsonb;
    work jsonb;
    nonempty boolean;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE ref_out AS ' || q INTO rep;
    IF jsonb_path_exists(rep, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift")') THEN
        RAISE EXCEPTION '%: unexpected accelerated reference', label;
    END IF;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE act_out AS ' || q INTO rep;
    node := jsonb_path_query_first(rep, 'strict $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
    work := node->'Sift'->'Granules';
    SELECT EXISTS (TABLE ref_out) INTO nonempty;
    SELECT (allow_empty OR nonempty) AND NOT EXISTS (
        (TABLE act_out EXCEPT ALL TABLE ref_out) UNION ALL (TABLE ref_out EXCEPT ALL TABLE act_out)
    ) INTO parity;
    tag := label;
    arms := coalesce((node->>'Stored Preaggregate Arms')::int, 0);
    streamed := coalesce((node->>'Streamed Arms')::int, 0);
    scanned := coalesce((work->>'Scanned')::int, 0);
    stored := coalesce((work->>'Answered From Stored Aggregates')::int, 0);
    DROP TABLE act_out, ref_out;
    IF NOT parity OR arms <> want_arms
       OR (want_arms = 3 AND expect_scanned_zero AND (scanned <> 0 OR stored = 0))
       OR (want_arms = 0 AND stored <> 0) THEN
        RAISE EXCEPTION '% failed: parity=%, arms=% (want %), streamed=%, scanned=%, stored=%',
            label, parity, arms, want_arms, streamed, scanned, stored;
    END IF;
    RETURN NEXT;
END $$;

-- 1. Raw-only fallback (no sift_preagg) and single-key vs paired-list cube comparison.
SELECT * FROM pg_temp.check_two('raw_only',
    pg_temp.rollup_sql('2012-04-01', '2012-04-30', 'date_trunc(''month'', f.stamp::timestamp)::date'), 0, false);

SELECT pg_temp.make_list_cube('cube_single', 'stamp', 'band', 'part');
SELECT * FROM pg_temp.check_two('single_key_only_partial_arms',
    pg_temp.rollup_sql('2012-04-01', '2012-04-30', 'date_trunc(''day'', f.stamp::timestamp)::date'), 1, false);
DROP INDEX cube_single;

-- 2. Paired-list DATE cube (granularity='part'): day, day cast, week ISO year boundary,
--    partial edges, shifted UNION month-end collapse, shifted ISO week, shared MATERIALIZED CTE, empty range.
SELECT pg_temp.make_list_cube('cube_day_part', 'stamp', 'band, lane', 'part');
SELECT * FROM pg_temp.check_two('part_day_bare',
    pg_temp.rollup_sql('2012-04-01', '2012-04-30', 'f.stamp'), 3);
SELECT * FROM pg_temp.check_two('part_day_cast',
    pg_temp.rollup_sql('2012-04-01', '2012-04-30', 'date_trunc(''day'', f.stamp::timestamp)::date'), 3);
SELECT * FROM pg_temp.check_two('part_week_iso_boundary',
    pg_temp.rollup_sql('2011-12-29', '2012-01-03', 'date_trunc(''week'', f.stamp::timestamp)::date'), 3);
SELECT * FROM pg_temp.check_two('part_partial_month',
    pg_temp.rollup_sql('2012-03-12', '2012-04-11', 'date_trunc(''month'', f.stamp::timestamp)::date'), 3);
SELECT * FROM pg_temp.check_two('part_shifted_month_end_collapse',
    pg_temp.rollup_sql('2012-04-01', '2012-04-30', 'date_trunc(''day'', f.stamp)::date',
                       'NOT MATERIALIZED', '', '2012-03-01', '2012-03-31',
                       '(date_trunc(''day'', f.stamp)::date + interval ''1 month'')::date'), 3);
SELECT * FROM pg_temp.check_two('part_shifted_iso_day_offset',
    pg_temp.rollup_sql('2012-01-01', '2012-01-07', 'f.stamp',
                       'NOT MATERIALIZED', '', '2011-12-25', '2011-12-31',
                       '(f.stamp + interval ''7 days'')::date'), 3);
SELECT * FROM pg_temp.check_two('part_shared_materialized_cte',
    pg_temp.rollup_sql('2012-04-01', '2012-04-30', 'date_trunc(''month'', f.stamp::timestamp)::date',
                       'MATERIALIZED'), 3);
SELECT * FROM pg_temp.check_two('part_empty_window',
    pg_temp.rollup_sql('2015-01-01', '2015-01-05', 'f.stamp'), 0, false, true);
DROP INDEX cube_day_part;

-- 3. Typed day expression cube (date_trunc('day', stamp::timestamp)) + combined month/day cubes.
SELECT pg_temp.make_list_cube('cube_month_part', 'date_trunc(''month'', stamp::timestamp)', 'band, lane', 'part');
-- Negative control: monthly-only cube declines partial month & day/week keys.
SELECT * FROM pg_temp.check_two('month_only_partial_declined',
    pg_temp.rollup_sql('2012-03-12', '2012-04-11', 'date_trunc(''month'', f.stamp::timestamp)::date'), 0, false);
SELECT pg_temp.make_list_cube('cube_day_expr', 'date_trunc(''day'', stamp::timestamp)', 'band, lane', 'part');
SELECT * FROM pg_temp.check_two('combined_day_bare',
    pg_temp.rollup_sql('2012-04-01', '2012-04-30', 'f.stamp'), 3);
SELECT * FROM pg_temp.check_two('combined_week_iso_boundary',
    pg_temp.rollup_sql('2011-12-29', '2012-01-03', 'date_trunc(''week'', f.stamp::timestamp)::date'), 3);
SELECT * FROM pg_temp.check_two('combined_shifted_day',
    pg_temp.rollup_sql('2012-04-01', '2012-04-30', 'date_trunc(''day'', f.stamp)::date',
                       'NOT MATERIALIZED', '', '2012-03-01', '2012-03-31',
                       '(date_trunc(''day'', f.stamp)::date + interval ''1 month'')::date'), 3);
DROP INDEX cube_month_part, cube_day_expr;

-- 4. Granule-level storage (granularity='granule'): day, week ISO boundary, shifted UNION,
--    sparse invalidation (dirty granules fall back to raw), and refresh back to zero scans.
SELECT pg_temp.make_list_cube('cube_day_gran', 'stamp', 'band, lane', 'granule');
SELECT * FROM pg_temp.check_two('gran_week_iso_boundary',
    pg_temp.rollup_sql('2011-12-29', '2012-01-03', 'date_trunc(''week'', f.stamp::timestamp)::date'), 3);
SELECT * FROM pg_temp.check_two('gran_shifted_month_end_collapse',
    pg_temp.rollup_sql('2012-04-01', '2012-04-30', 'date_trunc(''day'', f.stamp)::date',
                       'NOT MATERIALIZED', '', '2012-03-01', '2012-03-31',
                       '(date_trunc(''day'', f.stamp)::date + interval ''1 month'')::date'), 3);
SELECT * FROM pg_temp.check_two('gran_shared_materialized_cte',
    pg_temp.rollup_sql('2012-04-01', '2012-04-30', 'date_trunc(''day'', f.stamp::timestamp)::date',
                       'MATERIALIZED'), 3);

-- Lookup invalidation & refresh: dirty granules fall back, refresh returns to scanned=0.
UPDATE channels SET band = 'b0_v2' WHERE id = 1;
SELECT * FROM pg_temp.check_two('gran_lookup_dirty_fallback',
    pg_temp.rollup_sql('2011-12-20', '2012-04-30', 'date_trunc(''day'', f.stamp::timestamp)::date'), 1, false);
SELECT busy FROM sift.maintain('cube_day_gran'::regclass);
SELECT dirty_granules = 0 AS clean_after_lookup_refresh FROM sift.status() WHERE relation = 'cube_day_gran'::regclass;
SELECT * FROM pg_temp.check_two('gran_after_lookup_refresh',
    pg_temp.rollup_sql('2011-12-20', '2012-04-30', 'date_trunc(''day'', f.stamp::timestamp)::date'), 3);
UPDATE channels SET band = 'b0' WHERE id = 1;
SELECT busy FROM sift.maintain('cube_day_gran'::regclass);
DROP INDEX cube_day_gran;

-- 5. Omitted vs present measures: bucketed count FILTER vs cube without buckets.
SELECT pg_temp.make_list_cube('cube_no_buckets', 'stamp', 'band, lane', 'part', 'avg(amp), count(amp), per_fact');
SELECT * FROM pg_temp.check_two('omitted_buckets_declined',
    pg_temp.rollup_sql('2012-04-01', '2012-04-30', 'f.stamp', 'NOT MATERIALIZED',
                       'count(*) FILTER (WHERE v >= 12.0)'), 0, false);
DROP INDEX cube_no_buckets;

SELECT pg_temp.make_list_cube('cube_with_buckets', 'stamp', 'band, lane', 'part',
                              'avg(amp), count(amp), buckets(amp, 6, 12), per_fact');
SELECT * FROM pg_temp.check_two('present_buckets_bound',
    pg_temp.rollup_sql('2012-04-01', '2012-04-30', 'f.stamp', 'NOT MATERIALIZED',
                       'count(*) FILTER (WHERE v >= 12.0)'), 3);
DROP INDEX cube_with_buckets;

-- 6. Grouped map-key dependencies (jsonb_each + gauge_map) and shifted daily UNION on single-level map_preagg.
CREATE FUNCTION pg_temp.check_map(label text, q text, want_stored boolean)
RETURNS TABLE(tag text, parity boolean, stored int, scanned int)
LANGUAGE plpgsql AS $$
DECLARE
    rep jsonb;
    node jsonb;
    work jsonb;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE ref_map AS ' || q;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE act_map AS ' || q INTO rep;
    node := jsonb_path_query_first(rep, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    work := node->'Sift'->'Granules';
    SELECT EXISTS (TABLE ref_map) AND NOT EXISTS (
        (TABLE act_map EXCEPT ALL TABLE ref_map) UNION ALL (TABLE ref_map EXCEPT ALL TABLE act_map)
    ) INTO parity;
    tag := label;
    stored := coalesce((work->>'Answered From Stored Aggregates')::int, 0);
    scanned := coalesce((work->>'Scanned')::int, 0);
    DROP TABLE act_map, ref_map;
    IF NOT parity OR (want_stored AND (stored = 0 OR scanned <> 0)) OR (NOT want_stored AND stored <> 0) THEN
        RAISE EXCEPTION '% failed: parity=%, stored=%, scanned=%', label, parity, stored, scanned;
    END IF;
    RETURN NEXT;
END $$;

-- Negative control: map cube missing grouped map-key dependency (bus) cannot serve gauge_map join.
CREATE INDEX map_no_bus ON frames USING sift_preagg (device, stamp)
WITH (base = 'frames_col', unnest = 'payload.gauges.*', measures = 'avg(value), count(value)',
      granularity = 'part', refresh = 'manual');
SELECT * FROM pg_temp.check_map('map_missing_bus_dep_declined', $q$
    SELECT f.stamp, gm.label, count(*) AS n, round(avg((g.value #>> '{}')::float8)::numeric, 6) AS mean
    FROM frames f
    CROSS JOIN LATERAL jsonb_each(f.payload -> 'gauges') g
    LEFT JOIN gauge_map gm ON gm.bus = f.bus AND gm.pin = g.key
    WHERE f.stamp BETWEEN DATE '2012-04-01' AND DATE '2012-04-30'
    GROUP BY 1, 2
$q$, false);
DROP INDEX map_no_bus;

CREATE INDEX map_with_bus ON frames USING sift_preagg (device, stamp, bus)
WITH (base = 'frames_col', unnest = 'payload.gauges.*', measures = 'avg(value), count(value)',
      granularity = 'part', refresh = 'manual');
SELECT * FROM pg_temp.check_map('map_with_bus_dep_bound', $q$
    SELECT f.stamp, gm.label, count(*) AS n, round(avg((g.value #>> '{}')::float8)::numeric, 6) AS mean
    FROM frames f
    CROSS JOIN LATERAL jsonb_each(f.payload -> 'gauges') g
    LEFT JOIN gauge_map gm ON gm.bus = f.bus AND gm.pin = g.key
    WHERE f.stamp BETWEEN DATE '2012-04-01' AND DATE '2012-04-30'
    GROUP BY 1, 2
$q$, true);
SELECT * FROM pg_temp.check_map('map_shifted_day_union', $q$
    WITH u AS (
        SELECT f.stamp AS axis, f.bus, f.payload FROM frames f WHERE f.stamp BETWEEN DATE '2012-04-01' AND DATE '2012-04-30'
        UNION ALL
        SELECT (f.stamp + interval '1 month')::date AS axis, f.bus, f.payload FROM frames f WHERE f.stamp BETWEEN DATE '2012-03-01' AND DATE '2012-03-31'
    )
    SELECT u.axis, gm.label, count(*) AS n, round(avg((g.value #>> '{}')::float8)::numeric, 6) AS mean
    FROM u
    CROSS JOIN LATERAL jsonb_each(u.payload -> 'gauges') g
    LEFT JOIN gauge_map gm ON gm.bus = u.bus AND gm.pin = g.key
    GROUP BY 1, 2
$q$, true);
DROP INDEX map_with_bus;

-- 7. Sparse fact update (patched granules fall back to raw while clean granules stay on stored preagg)
--    and negative control for MATERIALIZED shared CTE with malformed JSONB exception.
SELECT pg_temp.make_list_cube('cube_sparse_gran', 'stamp', 'band, lane', 'granule');
UPDATE frames SET payload = jsonb_set(payload, '{ticks,0,amp}', '9'::jsonb) WHERE seq IN (10, 200, 400);
SELECT * FROM pg_temp.check_two('gran_sparse_fact_fallback',
    pg_temp.rollup_sql('2011-12-20', '2012-04-30', 'date_trunc(''day'', f.stamp::timestamp)::date'), 3, false);
DROP INDEX cube_sparse_gran;

INSERT INTO frames VALUES (99999, 1, DATE '2012-04-15', 0, '{"ticks": "bad"}'::jsonb);
SELECT pg_temp.make_list_cube('cube_bad_guard', 'stamp', 'band, lane', 'part');
DO $$
DECLARE
    pg_state text;
    sift_state text;
    q text := pg_temp.rollup_sql('2012-04-01', '2012-04-30',
                                 'date_trunc(''month'', f.stamp::timestamp)::date', 'MATERIALIZED');
BEGIN
    SET LOCAL sift.enable_agg = off;
    BEGIN
        EXECUTE q;
    EXCEPTION WHEN OTHERS THEN
        pg_state := SQLSTATE;
    END;
    SET LOCAL sift.enable_agg = on;
    BEGIN
        EXECUTE q;
    EXCEPTION WHEN OTHERS THEN
        sift_state := SQLSTATE;
    END;
    IF pg_state IS NULL OR pg_state IS DISTINCT FROM sift_state THEN
        RAISE EXCEPTION 'malformed CTE error mismatch: pg=%, sift=%', pg_state, sift_state;
    END IF;
END $$;
DROP INDEX cube_bad_guard;
DELETE FROM frames WHERE seq = 99999;

DROP FUNCTION pg_temp.make_list_cube(text, text, text, text, text, text),
              pg_temp.rollup_sql(date, date, text, text, text, date, date, text),
              pg_temp.check_two(text, text, int, boolean, boolean),
              pg_temp.check_map(text, text, boolean);
DROP TABLE frames, gauge_map, channels, devices;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif

RESET sift.async_maintenance;
RESET timezone;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;
