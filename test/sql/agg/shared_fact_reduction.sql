-- RC9 Aggregate Lane 5: shared fact reduction, materialized decoded CTEs, and injective/non-injective date-shift placement.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.parallel_scan = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.async_maintenance = off;

-- Part 1: Fact-side shared reduction (scalar + independent array fan-out, duplicate weights, collisions, sparse/empty permits)
-- and injective vs non-injective date-shift placement.
CREATE TEMP TABLE devices (
    device_id int PRIMARY KEY,
    net text NOT NULL,
    racks text[],
    coils text[]
);
INSERT INTO devices VALUES
    (1, 'east', ARRAY['r1', 'r1', 'r2'], ARRAY['c1', 'c2']),
    (2, 'east', ARRAY['r2'], ARRAY[]::text[]),
    (3, 'west', NULL, ARRAY['c1', 'c1']),
    (4, 'west', ARRAY['r1', 'r3'], ARRAY['c2', 'c3']),
    (5, 'west', ARRAY['r2', 'r3'], ARRAY['c3']);

CREATE TEMP TABLE channels (
    device_id int PRIMARY KEY,
    permit_tag text NOT NULL
);
INSERT INTO channels VALUES (1, 'p'), (2, 'p'), (3, 'p'), (4, 'p');

CREATE TEMP TABLE channel_maps (
    raw_band text PRIMARY KEY,
    mapped_band text NOT NULL
);
INSERT INTO channel_maps VALUES ('b0', 'alpha'), ('b1', 'alpha'), ('b2', 'beta');

CREATE TEMP TABLE ticks (
    seq int PRIMARY KEY,
    device_id int NOT NULL,
    tick_day date NOT NULL,
    band text NOT NULL,
    val float8 NOT NULL
);
INSERT INTO ticks
SELECT
    i,
    1 + (i % 5),
    CASE
        WHEN i % 4 = 0 THEN DATE '2024-01-29' + (i % 3)
        WHEN i % 4 = 1 THEN DATE '2025-01-29' + (i % 3)
        WHEN i % 4 = 2 THEN DATE '2024-03-29' + (i % 3)
        ELSE DATE '2025-03-29' + (i % 3)
    END,
    'b' || (i % 3),
    (i % 11)::float8
FROM generate_series(1, 3600) i;

CREATE INDEX ticks_col ON ticks USING sift_col (seq, device_id, tick_day, band, val)
WITH (key_order = 'device_id, tick_day', preagg = 'off');

CREATE INDEX ticks_day_cube ON ticks USING sift_preagg (device_id, tick_day, band)
WITH (base = 'ticks_col', measures = 'avg(val), count(distinct seq), buckets(val, 4, 8)');

VACUUM (FREEZE, ANALYZE) devices, channels, channel_maps, ticks;

CREATE FUNCTION pg_temp.check_query(label text, q text, check_exact_float bool DEFAULT true)
RETURNS TABLE(case_name text, parity_ok bool, exact_parity_ok bool, sift_aggs int, scanned int, stored int)
LANGUAGE plpgsql AS $$
DECLARE
    rep jsonb;
    diff_off bigint;
    diff_ex bigint := 0;
BEGIN
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _l5_ref AS ' || q;

    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    PERFORM set_config('sift.agg_exact_float', 'off', true);
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE _l5_act AS ' || q INTO rep;

    SELECT count(*) INTO diff_off FROM (
        (SELECT * FROM _l5_act EXCEPT ALL SELECT * FROM _l5_ref)
        UNION ALL
        (SELECT * FROM _l5_ref EXCEPT ALL SELECT * FROM _l5_act)
    ) d;
    DROP TABLE _l5_act;

    IF check_exact_float THEN
        PERFORM set_config('sift.agg_exact_float', 'on', true);
        EXECUTE 'CREATE TEMP TABLE _l5_act AS ' || q;
        SELECT count(*) INTO diff_ex FROM (
            (SELECT * FROM _l5_act EXCEPT ALL SELECT * FROM _l5_ref)
            UNION ALL
            (SELECT * FROM _l5_ref EXCEPT ALL SELECT * FROM _l5_act)
        ) d;
        DROP TABLE _l5_act;
        PERFORM set_config('sift.agg_exact_float', 'off', true);
    END IF;
    DROP TABLE _l5_ref;

    case_name := label;
    parity_ok := (diff_off = 0);
    exact_parity_ok := (diff_ex = 0);
    SELECT count(*),
           coalesce(sum((n->'Sift'->'Granules'->>'Scanned')::int), 0),
           coalesce(sum((n->'Sift'->'Granules'->>'Answered From Stored Aggregates')::int), 0)
    INTO sift_aggs, scanned, stored
    FROM jsonb_path_query(rep, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")') n;
    RETURN NEXT;
END $$;

-- 1a. Multi-arm scalar + independent array fan-out with duplicate weights, null/empty arrays,
--     mapping collisions, distinct counts, weighted averages, and threshold bands.
CREATE TEMP VIEW shared_fanout_q AS
WITH wave AS (
    SELECT t.seq, t.device_id,
           'curr'::text AS cycle,
           t.tick_day AS tick,
           m.mapped_band AS label,
           t.val
    FROM ticks t
    JOIN channels p ON p.device_id = t.device_id
    JOIN channel_maps m ON m.raw_band = t.band
    WHERE t.tick_day BETWEEN DATE '2025-01-29' AND DATE '2025-03-31'
    UNION ALL
    SELECT t.seq, t.device_id,
           'prev'::text AS cycle,
           (t.tick_day + 365)::date AS tick,
           m.mapped_band AS label,
           t.val
    FROM ticks t
    JOIN channels p ON p.device_id = t.device_id
    JOIN channel_maps m ON m.raw_band = t.band
    WHERE t.tick_day BETWEEN DATE '2024-01-29' AND DATE '2024-03-31'
)
SELECT dim_kind, dim_val, cycle, tick, label,
       round(avg(val)::numeric, 6) AS avg_val,
       sum(val) AS sum_val,
       count(*) AS n_rows,
       count(DISTINCT device_id) AS n_devices,
       count(DISTINCT seq) AS n_ticks,
       count(*) FILTER (WHERE val >= 8) AS hi_band,
       count(*) FILTER (WHERE val >= 4 AND val < 8) AS mid_band,
       count(*) FILTER (WHERE val < 4) AS lo_band
FROM (
    SELECT 'rack'::text AS dim_kind, r AS dim_val, w.cycle, w.tick, w.label, w.device_id, w.seq, w.val
    FROM wave w JOIN devices d ON d.device_id = w.device_id LEFT JOIN LATERAL unnest(d.racks) r ON true
    UNION ALL
    SELECT 'coil'::text, c, w.cycle, w.tick, w.label, w.device_id, w.seq, w.val
    FROM wave w JOIN devices d ON d.device_id = w.device_id LEFT JOIN LATERAL unnest(d.coils) c ON true
    UNION ALL
    SELECT 'net'::text, d.net, w.cycle, w.tick, w.label, w.device_id, w.seq, w.val
    FROM wave w JOIN devices d ON d.device_id = w.device_id
    UNION ALL
    SELECT 'all'::text, NULL::text, w.cycle, w.tick, w.label, w.device_id, w.seq, w.val
    FROM wave w
) AS arms
GROUP BY dim_kind, dim_val, cycle, tick, label;

SELECT case_name, parity_ok, exact_parity_ok, sift_aggs = 1 AS single_pass
FROM pg_temp.check_query('shared_fanout_full', 'SELECT * FROM shared_fanout_q');

-- 1b. Sparse and empty authorization permits preserve exact parity and single-pass reduction.
DELETE FROM channels WHERE device_id IN (2, 3, 4);
SELECT case_name, parity_ok, exact_parity_ok, sift_aggs = 1 AS single_pass
FROM pg_temp.check_query('shared_fanout_sparse', 'SELECT * FROM shared_fanout_q');

DELETE FROM channels;
SELECT case_name, parity_ok, exact_parity_ok, sift_aggs <= 1 AS single_pass
FROM pg_temp.check_query('shared_fanout_empty', 'SELECT * FROM shared_fanout_q');

INSERT INTO channels VALUES (1, 'p'), (2, 'p'), (3, 'p'), (4, 'p');

-- 1c. Injective date-shift placement: integer offset, pure-day interval offset, and UNION ALL shifted arm with period key.
SELECT case_name, parity_ok, exact_parity_ok, scanned = 0 AS zero_raw, stored > 0 AS used_stored
FROM pg_temp.check_query(
    'injective_date_sub_int',
    $$SELECT device_id, tick_day - 364 AS shifted, band, count(*) AS n, sum(val) AS s
      FROM ticks WHERE tick_day BETWEEN DATE '2025-01-29' AND DATE '2025-03-31'
      GROUP BY device_id, tick_day - 364, band$$
);

SELECT case_name, parity_ok, exact_parity_ok, scanned = 0 AS zero_raw, stored > 0 AS used_stored
FROM pg_temp.check_query(
    'injective_date_add_days_iv',
    $$SELECT device_id, (tick_day + interval '7 days')::date AS shifted, band, count(*) AS n, sum(val) AS s
      FROM ticks WHERE tick_day BETWEEN DATE '2025-01-29' AND DATE '2025-03-31'
      GROUP BY device_id, (tick_day + interval '7 days')::date, band$$
);

SELECT case_name, parity_ok, exact_parity_ok, sift_aggs = 1 AS single_pass
FROM pg_temp.check_query(
    'injective_union_with_cycle',
    $$WITH u AS (
          SELECT device_id, 'curr'::text AS cycle, tick_day AS tick, band, val
          FROM ticks WHERE tick_day BETWEEN DATE '2025-01-29' AND DATE '2025-03-31'
          UNION ALL
          SELECT device_id, 'prev'::text AS cycle, (tick_day + interval '365 days')::date AS tick, band, val
          FROM ticks WHERE tick_day BETWEEN DATE '2024-01-29' AND DATE '2024-03-31'
      )
      SELECT device_id, cycle, tick, band, count(*) AS n, sum(val) AS s
      FROM u GROUP BY device_id, cycle, tick, band$$
);

-- 1d. Non-injective / many-to-one preservation:
--     - UNION ALL without cycle (arms collide onto same shifted date)
--     - + interval '1 month' (Jan 29/30/31 -> Feb 28 and Mar 30/31 -> Apr 30)
SELECT case_name, parity_ok, exact_parity_ok
FROM pg_temp.check_query(
    'non_injective_union_no_cycle',
    $$WITH u AS (
          SELECT device_id, tick_day AS tick, band, val
          FROM ticks WHERE tick_day BETWEEN DATE '2025-01-29' AND DATE '2025-03-31'
          UNION ALL
          SELECT device_id, (tick_day + 365)::date AS tick, band, val
          FROM ticks WHERE tick_day BETWEEN DATE '2024-01-29' AND DATE '2024-03-31'
      )
      SELECT device_id, tick, band, count(*) AS n, sum(val) AS s
      FROM u GROUP BY device_id, tick, band$$
);

SELECT case_name, parity_ok, exact_parity_ok
FROM pg_temp.check_query(
    'non_injective_month_end_clamp',
    $$SELECT device_id, (tick_day + interval '1 month')::date AS shifted, band, count(*) AS n, sum(val) AS s
      FROM ticks WHERE tick_day BETWEEN DATE '2025-01-29' AND DATE '2025-03-31'
      GROUP BY device_id, (tick_day + interval '1 month')::date, band$$
);

-- Part 2: Two-Level Aggregate with materialized shared decoded CTE and shifted day UNION ALL (including month-end collapse).
CREATE TEMP TABLE nodes (id int PRIMARY KEY, rev text NOT NULL);
CREATE TEMP TABLE dict (
    id int PRIMARY KEY, rev text, lead text, pin text, circuit text, socket text,
    UNIQUE (rev, lead, pin)
);
CREATE TEMP TABLE frames (
    seq int PRIMARY KEY, node_id int NOT NULL, stamp date NOT NULL, payload jsonb NOT NULL
);
INSERT INTO nodes SELECT i, 'v' || (i % 2) FROM generate_series(1, 6) i;
INSERT INTO dict
SELECT 3 * j + i, 'v' || j, 'w' || i, 'p' || i, 'c' || j, 's' || i
FROM generate_series(0, 1) j CROSS JOIN generate_series(1, 3) i;
INSERT INTO frames
SELECT i, 1 + (i % 6), DATE '2025-03-01' + ((i / 6) % 61),
       jsonb_build_object('ticks', jsonb_build_array(
           jsonb_build_object('a', 'w' || (1 + i % 3), 'b', 'p' || (1 + i % 3), 'amp', (i % 17)::float8),
           jsonb_build_object('a', 'w2', 'b', 'p2', 'amp', (2 + i % 19)::float8)
       )) || CASE WHEN i % 13 = 0 THEN '{"native":true}'::jsonb ELSE '{}'::jsonb END
FROM generate_series(0, 4095) i;

CREATE INDEX nodes_log ON nodes USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dict_log ON dict USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX frames_col ON frames USING sift_col (seq, node_id, stamp, payload)
WITH (key_order = 'node_id, stamp', paths = 'payload.native astext, payload.ticks[]{a astext, b astext, amp float8}', preagg = 'off');

CREATE INDEX frames_day_raw ON frames USING sift_preagg (node_id, stamp)
WITH (base = 'frames_col', unnest = 'payload.ticks', dims = 'circuit, socket',
      measures = 'avg(amp), count(amp), per_fact', granularity = 'part',
      list_lookup = 'node_id -> nodes(id, rev) | dict(rev, lead=a, pin=b) -> (circuit, socket) where circuit IS NOT NULL bypass payload.native');

VACUUM (FREEZE, ANALYZE) nodes, dict, frames;

CREATE FUNCTION pg_temp.check_two(label text, q text)
RETURNS TABLE(case_name text, parity_ok bool, arms int, scanned int, stored int)
LANGUAGE plpgsql AS $$
DECLARE
    rep jsonb;
    layer jsonb;
    diff_cnt bigint;
BEGIN
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _l5_ref AS ' || q;

    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE _l5_act AS ' || q INTO rep;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM _l5_act EXCEPT ALL SELECT * FROM _l5_ref)
        UNION ALL
        (SELECT * FROM _l5_ref EXCEPT ALL SELECT * FROM _l5_act)
    ) d;
    DROP TABLE _l5_act, _l5_ref;

    layer := jsonb_path_query_first(rep, 'strict $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
    case_name := label;
    parity_ok := (diff_cnt = 0);
    arms := coalesce((layer->>'Stored Preaggregate Arms')::int, 0);
    scanned := coalesce((layer->'Sift'->'Granules'->>'Scanned')::int, -1);
    stored := coalesce((layer->'Sift'->'Granules'->>'Answered From Stored Aggregates')::int, 0);
    RETURN NEXT;
END $$;

-- 2a. Materialized shared decoded CTE across 3 arms (2 filtered post-SRF, 1 whole unconditional).
SELECT case_name, parity_ok, arms = 3 AS all_arms, scanned = 0 AS zero_raw, stored > 0 AS used_stored
FROM pg_temp.check_two(
    'materialized_decoded_cte',
    $$WITH events AS NOT MATERIALIZED (
          SELECT f.seq, f.node_id, f.payload, n.rev, date_trunc('month', f.stamp::timestamp)::date AS axis
          FROM frames f JOIN nodes n ON n.id = f.node_id
          WHERE f.stamp BETWEEN DATE '2025-04-01' AND DATE '2025-04-30'
      ), decoded AS MATERIALIZED (
          SELECT e.seq, e.node_id, e.axis, t.amp,
                 CASE WHEN e.payload ? 'native' THEN t.a ELSE d.circuit END AS lane,
                 CASE WHEN e.payload ? 'native' THEN t.b ELSE d.socket END AS tap
          FROM events e
          CROSS JOIN LATERAL jsonb_to_recordset(e.payload -> 'ticks') t(a text, b text, amp float8)
          LEFT JOIN LATERAL (
              SELECT circuit, socket FROM dict w
              WHERE w.rev = e.rev AND w.lead = t.a AND w.pin = t.b
                AND w.circuit IS NOT NULL AND NOT (e.payload ? 'native')
              LIMIT 1
          ) d ON true
      ), strata AS (
          SELECT seq, node_id, axis, lane, tap, avg(amp) AS v, count(*) AS n
          FROM decoded WHERE lane IS NOT NULL GROUP BY 1, 2, 3, 4, 5
          UNION ALL
          SELECT seq, node_id, axis, lane, NULL::text, avg(amp), count(*)
          FROM decoded WHERE lane IS NOT NULL GROUP BY 1, 2, 3, 4
          UNION ALL
          SELECT seq, node_id, axis, NULL::text, NULL::text, avg(amp), count(*)
          FROM decoded GROUP BY 1, 2, 3
      )
      SELECT axis, lane, tap, round(avg(v)::numeric, 6) AS mean, sum(n) AS samples, count(*) AS frames
      FROM strata GROUP BY 1, 2, 3$$
);

-- 2b. Shifted day UNION ALL (Mar 30/31 + interval '1 month' -> Apr 30) on raw date daily cube.
SELECT case_name, parity_ok, arms = 3 AS all_arms, scanned = 0 AS zero_raw, stored > 0 AS used_stored
FROM pg_temp.check_two(
    'shifted_day_raw_cube',
    $$WITH events AS NOT MATERIALIZED (
          SELECT f.seq, f.node_id, f.payload, n.rev, date_trunc('day', f.stamp)::date AS axis
          FROM frames f JOIN nodes n ON n.id = f.node_id
          WHERE f.stamp BETWEEN DATE '2025-04-01' AND DATE '2025-04-30'
          UNION ALL
          SELECT f.seq, f.node_id, f.payload, n.rev, (date_trunc('day', f.stamp)::date + interval '1 month')::date AS axis
          FROM frames f JOIN nodes n ON n.id = f.node_id
          WHERE f.stamp BETWEEN DATE '2025-03-01' AND DATE '2025-03-31'
      ), decoded AS NOT MATERIALIZED (
          SELECT e.seq, e.node_id, e.axis, t.amp,
                 CASE WHEN e.payload ? 'native' THEN t.a ELSE d.circuit END AS lane,
                 CASE WHEN e.payload ? 'native' THEN t.b ELSE d.socket END AS tap
          FROM events e
          CROSS JOIN LATERAL jsonb_to_recordset(e.payload -> 'ticks') t(a text, b text, amp float8)
          LEFT JOIN LATERAL (
              SELECT circuit, socket FROM dict w
              WHERE w.rev = e.rev AND w.lead = t.a AND w.pin = t.b
                AND w.circuit IS NOT NULL AND NOT (e.payload ? 'native')
              LIMIT 1
          ) d ON true
      ), strata AS (
          SELECT seq, node_id, axis, lane, tap, avg(amp) AS v, count(*) AS n
          FROM decoded WHERE lane IS NOT NULL GROUP BY 1, 2, 3, 4, 5
          UNION ALL
          SELECT seq, node_id, axis, lane, NULL::text, avg(amp), count(*)
          FROM decoded WHERE lane IS NOT NULL GROUP BY 1, 2, 3, 4
          UNION ALL
          SELECT seq, node_id, axis, NULL::text, NULL::text, avg(amp), count(*)
          FROM decoded GROUP BY 1, 2, 3
      )
      SELECT axis, lane, tap, round(avg(v)::numeric, 6) AS mean, sum(n) AS samples, count(*) AS frames
      FROM strata GROUP BY 1, 2, 3$$
);

-- 2c. Same shifted day UNION ALL on date_trunc('day', stamp::timestamp) expression daily cube.
DROP INDEX frames_day_raw;
CREATE INDEX frames_day_expr ON frames USING sift_preagg (node_id, date_trunc('day', stamp::timestamp))
WITH (base = 'frames_col', unnest = 'payload.ticks', dims = 'circuit, socket',
      measures = 'avg(amp), count(amp), per_fact', granularity = 'part',
      list_lookup = 'node_id -> nodes(id, rev) | dict(rev, lead=a, pin=b) -> (circuit, socket) where circuit IS NOT NULL bypass payload.native');

SELECT case_name, parity_ok, arms = 3 AS all_arms, scanned = 0 AS zero_raw, stored > 0 AS used_stored
FROM pg_temp.check_two(
    'shifted_day_expr_cube',
    $$WITH events AS NOT MATERIALIZED (
          SELECT f.seq, f.node_id, f.payload, n.rev, date_trunc('day', f.stamp)::date AS axis
          FROM frames f JOIN nodes n ON n.id = f.node_id
          WHERE f.stamp BETWEEN DATE '2025-04-01' AND DATE '2025-04-30'
          UNION ALL
          SELECT f.seq, f.node_id, f.payload, n.rev, (date_trunc('day', f.stamp)::date + interval '1 month')::date AS axis
          FROM frames f JOIN nodes n ON n.id = f.node_id
          WHERE f.stamp BETWEEN DATE '2025-03-01' AND DATE '2025-03-31'
      ), decoded AS NOT MATERIALIZED (
          SELECT e.seq, e.node_id, e.axis, t.amp,
                 CASE WHEN e.payload ? 'native' THEN t.a ELSE d.circuit END AS lane,
                 CASE WHEN e.payload ? 'native' THEN t.b ELSE d.socket END AS tap
          FROM events e
          CROSS JOIN LATERAL jsonb_to_recordset(e.payload -> 'ticks') t(a text, b text, amp float8)
          LEFT JOIN LATERAL (
              SELECT circuit, socket FROM dict w
              WHERE w.rev = e.rev AND w.lead = t.a AND w.pin = t.b
                AND w.circuit IS NOT NULL AND NOT (e.payload ? 'native')
              LIMIT 1
          ) d ON true
      ), strata AS (
          SELECT seq, node_id, axis, lane, tap, avg(amp) AS v, count(*) AS n
          FROM decoded WHERE lane IS NOT NULL GROUP BY 1, 2, 3, 4, 5
          UNION ALL
          SELECT seq, node_id, axis, lane, NULL::text, avg(amp), count(*)
          FROM decoded WHERE lane IS NOT NULL GROUP BY 1, 2, 3, 4
          UNION ALL
          SELECT seq, node_id, axis, NULL::text, NULL::text, avg(amp), count(*)
          FROM decoded GROUP BY 1, 2, 3
      )
      SELECT axis, lane, tap, round(avg(v)::numeric, 6) AS mean, sum(n) AS samples, count(*) AS frames
      FROM strata GROUP BY 1, 2, 3$$
);

-- Cleanup
DROP VIEW shared_fanout_q;
DROP FUNCTION pg_temp.check_query(text, text, bool), pg_temp.check_two(text, text);
DROP TABLE frames, dict, nodes, ticks, channel_maps, channels, devices;
RESET sift.async_maintenance;
RESET timezone;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.parallel_scan;
RESET sift.test_create_format1;
RESET client_min_messages;
DROP EXTENSION pg_sift;
