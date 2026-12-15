-- Exact DISTINCT spill instrumentation (count, bytes, partitions) and grouping-sets
-- memory sharing across 3-arm Two-Level Aggregate with conditional DISTINCT buckets,
-- skewed overlapping cohort memberships, NULL keys, empty groups, and mixed stored/streamed arms.
SET client_min_messages = error;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.async_maintenance = off;
SET hash_mem_multiplier = 2;

CREATE TEMP TABLE devices (
    device_id int PRIMARY KEY,
    band      text,
    cohorts   text[]
);
-- Skewed cohorts: device 1 belongs to BOTH cohorts 'alpha' and 'beta' with a duplicate 'alpha' entry;
-- devices 2..6 share target 'alpha'; device 7 has NULL cohort; device 8 has empty array.
INSERT INTO devices VALUES
    (1, 'hi',   ARRAY['alpha', 'alpha', 'beta']),
    (2, 'hi',   ARRAY['alpha']),
    (3, 'hi',   ARRAY['alpha', 'gamma']),
    (4, 'mid',  ARRAY['alpha']),
    (5, 'mid',  ARRAY['beta']),
    (6, 'low',  ARRAY['alpha', 'beta']),
    (7, NULL,   ARRAY[NULL::text]),
    (8, 'low',  ARRAY[]::text[]);

CREATE TEMP TABLE channels (
    channel_id int PRIMARY KEY,
    lane       text NOT NULL
);
INSERT INTO channels VALUES (0, 'c0'), (1, 'c1'), (2, 'c2');

CREATE TEMP TABLE ticks (
    seq        int PRIMARY KEY,
    device_id  int NOT NULL,
    channel_id int NOT NULL,
    stamp      date NOT NULL,
    payload    jsonb NOT NULL
);
-- Skewed distribution: 60% of ticks hit device 1 (shared across cohorts), rest spread across 2..8.
INSERT INTO ticks
SELECT i,
       CASE WHEN i % 5 < 3 THEN 1 ELSE 2 + (i % 7) END,
       i % 3,
       DATE '2030-01-01' + (i % 90),
       jsonb_build_object(
           'bands', jsonb_build_array(
               jsonb_build_object('k', 'k' || (i % 6), 's', 's' || (i % 4), 'v', (i % 32)::float8),
               jsonb_build_object('k', 'k' || ((i + 1) % 6), 's', 's' || ((i + 1) % 4), 'v', ((i * 7) % 32)::float8)
           )
       )
FROM generate_series(1, 6144) AS t(i);

CREATE INDEX ticks_col ON ticks USING sift_col (seq, device_id, channel_id, stamp, payload)
    WITH (key_order = 'device_id, stamp', paths = 'payload.bands[]{k astext, s astext, v float8}', preagg = 'off');
CREATE INDEX ticks_preagg ON ticks USING sift_preagg (device_id, stamp, channel_id)
    WITH (base = 'ticks_col', unnest = 'payload.bands', dims = 'k, s',
          measures = 'avg(v), count(v), per_fact', granularity = 'part');
VACUUM (FREEZE, ANALYZE) ticks, devices, channels;

-- Verify 3-arm Two-Level Aggregate with GROUPING SETS, conditional DISTINCT (both FILTER and CASE WHEN),
-- overlapping memberships, NULL keys, collisions between levels, and spill/memory instrumentation.
CREATE FUNCTION pg_temp.check_rollup(
    parts      int,
    lo_date    date,
    hi_date    date,
    allowance  text,
    use_case   boolean,
    check_text boolean DEFAULT false
) RETURNS TABLE (
    parity     boolean,
    writes     bigint,
    reads      bigint,
    spills     bigint,
    bytes      bigint,
    sparts     bigint,
    peak       bigint,
    budget     bigint,
    text_ok    boolean
) LANGUAGE plpgsql AS $$
DECLARE
    dist_lo  text := CASE WHEN use_case
        THEN 'count(DISTINCT CASE WHEN amp < 8 THEN seq END)'
        ELSE 'count(DISTINCT seq) FILTER (WHERE amp < 8)' END;
    dist_mid text := CASE WHEN use_case
        THEN 'count(DISTINCT CASE WHEN amp >= 8 AND amp < 24 THEN seq END)'
        ELSE 'count(DISTINCT seq) FILTER (WHERE amp >= 8 AND amp < 24)' END;
    dist_hi  text := CASE WHEN use_case
        THEN 'count(DISTINCT CASE WHEN amp >= 24 THEN seq END)'
        ELSE 'count(DISTINCT seq) FILTER (WHERE amp >= 24)' END;
    gsets    text := CASE WHEN parts = 4
        THEN '(cohort, k, s), (cohort, k), (k, s), ()'
        ELSE '(cohort, k, s), (cohort, k)' END;
    q text;
    j jsonb;
    n jsonb;
    m jsonb;
    tline text;
    txt text := '';
    diff bigint;
BEGIN
    q := format($q$
        WITH cohort_map AS (
            SELECT DISTINCT d.device_id, c.cohort
            FROM devices d
            LEFT JOIN LATERAL unnest(d.cohorts) AS c(cohort) ON true
        ),
        base AS NOT MATERIALIZED (
            SELECT t.seq, t.device_id, e.k, e.s, e.v
            FROM ticks t
            CROSS JOIN LATERAL jsonb_to_recordset(t.payload -> 'bands') AS e(k text, s text, v float8)
            WHERE t.stamp BETWEEN %L AND %L
        ),
        arms AS (
            SELECT seq, device_id, k, s, avg(v) AS amp FROM base GROUP BY 1, 2, 3, 4
            UNION ALL
            SELECT seq, device_id, k, NULL::text AS s, avg(v) AS amp FROM base GROUP BY 1, 2, 3
            UNION ALL
            SELECT seq, device_id, NULL::text AS k, NULL::text AS s, avg(v) AS amp FROM base GROUP BY 1, 2
        )
        SELECT cm.cohort, a.k, a.s,
               count(*) AS cells,
               count(DISTINCT a.seq) AS total_ev,
               %s AS lo_ev,
               %s AS mid_ev,
               %s AS hi_ev
        FROM arms a
        JOIN cohort_map cm ON cm.device_id = a.device_id
        GROUP BY GROUPING SETS (%s)
    $q$, lo_date, hi_date, dist_lo, dist_mid, dist_hi, gsets);

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL work_mem = '16MB';
    EXECUTE 'CREATE TEMP TABLE ref_out AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    PERFORM set_config('work_mem', allowance, true);
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, BUFFERS, FORMAT JSON) CREATE TEMP TABLE got_out AS ' || q INTO j;

    n := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
    IF n IS NULL OR jsonb_array_length(n->'Grouping Sets') IS DISTINCT FROM parts THEN
        RAISE EXCEPTION 'expected Sift Two-Level Aggregate with % grouping sets', parts;
    END IF;

    SELECT count(*) INTO diff
    FROM ((TABLE got_out EXCEPT ALL TABLE ref_out) UNION ALL (TABLE ref_out EXCEPT ALL TABLE got_out)) d;
    parity := (diff = 0);
    DROP TABLE got_out, ref_out;

    m := n #> '{Sift,I/O and Memory}';
    writes := coalesce((n->>'Temp Written Blocks')::bigint, 0);
    reads  := coalesce((n->>'Temp Read Blocks')::bigint, 0);
    spills := coalesce((m->>'Spill Count')::bigint, 0);
    bytes  := coalesce((m->>'Spill Bytes')::bigint, 0);
    sparts := coalesce((m->>'Spill Partitions')::bigint, 0);
    peak   := coalesce((m->>'Peak Memory')::bigint, 0);
    budget := coalesce((m->>'Memory Budget')::bigint, 0);

    text_ok := true;
    IF check_text THEN
        FOR tline IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
            txt := txt || tline || E'\n';
        END LOOP;
        text_ok := txt ~ 'I/O and Memory: .* [1-9][0-9]* spills? \([0-9.]+ MB\), [1-9][0-9]* partitions?';
    END IF;
    RETURN NEXT;
END
$$;

-- 1) Positive low-budget spill control (1MB): must exercise temp storage and report spills, bytes, partitions in JSON & TEXT
SELECT parity,
       (writes > 0 AND reads > 0) AS temp_used,
       (spills > 0 AND bytes > 0 AND sparts > 0) AS spill_reported,
       (peak > 0 AND budget > 0) AS mem_reported,
       text_ok
FROM pg_temp.check_rollup(4, '2030-01-01', '2030-03-31', '1MB', false, true);

-- 2) CASE WHEN conditional DISTINCT fusion parity + low-budget spill control
SELECT parity,
       (writes > 0 AND reads > 0) AS temp_used,
       (spills > 0 AND bytes > 0 AND sparts > 0) AS spill_reported
FROM pg_temp.check_rollup(4, '2030-01-01', '2030-03-31', '1MB', true, false);

-- 3) Reduced (2 sets) vs full (4 sets) and monthly (31d) vs wide (90d) temp bounds at 8MB:
--    all must achieve exact parity and stay within deterministic temp bounds (0 temp blocks at 8MB)
SELECT label, parity,
       (writes = 0 AND reads = 0 AND spills = 0) AS zero_spill,
       (peak > 0 AND budget > 0) AS mem_reported
FROM (VALUES
    ('wide_4sets',    4, DATE '2030-01-01', DATE '2030-03-31', '8MB'),
    ('wide_2sets',    2, DATE '2030-01-01', DATE '2030-03-31', '8MB'),
    ('monthly_4sets', 4, DATE '2030-01-01', DATE '2030-01-31', '8MB'),
    ('empty_window',  4, DATE '2035-01-01', DATE '2035-01-31', '2MB')
) AS c(label, parts, lo_d, hi_d, mem)
CROSS JOIN LATERAL pg_temp.check_rollup(parts, lo_d, hi_d, mem, false, false)
ORDER BY label COLLATE "C";

DROP FUNCTION pg_temp.check_rollup(int, date, date, text, boolean, boolean);
DROP TABLE ticks, channels, devices;
RESET hash_mem_multiplier;
RESET sift.async_maintenance;
RESET timezone;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
