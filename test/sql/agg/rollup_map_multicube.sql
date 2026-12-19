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
SET maintenance_work_mem = '96MB';
SET work_mem = '64MB';
SET hash_mem_multiplier = 2;

-- Synthetic telemetry schema: receivers, dictionary (mapped-list lookup), bursts (2 years).
CREATE TEMP TABLE receivers (id int PRIMARY KEY, firmware text NOT NULL);
CREATE TEMP TABLE dictionary (
    id int PRIMARY KEY, firmware text, lead text, pin text, circuit text, socket text,
    UNIQUE (firmware, lead, pin)
);
CREATE TEMP TABLE bursts (
    seq int PRIMARY KEY,
    receiver int NOT NULL,
    stamp date NOT NULL,
    retired date,
    d1 int NOT NULL,
    d2 int NOT NULL,
    d3 int NOT NULL,
    d4 int NOT NULL,
    d5 int NOT NULL,
    payload jsonb NOT NULL
);

INSERT INTO receivers SELECT i, 'v' || (i % 2) FROM generate_series(1, 6) i;
INSERT INTO dictionary
SELECT 384 * j + i, 'v' || j, 'w' || i, 'p' || i, 'c' || (i % 13), 's' || i
FROM generate_series(0, 1) j CROSS JOIN generate_series(1, 384) i;

INSERT INTO bursts
SELECT i,
       1 + (i % 6),
       DATE '2011-03-01' + ((i / 6) % 730),
       NULL,
       (i / 7) % 11,
       (i / 13) % 17,
       (i / 19) % 23,
       (i / 29) % 31,
       (i / 37) % 41,
       jsonb_build_object(
           'ticks', (
               SELECT jsonb_agg(jsonb_build_object(
                   'a', 'w' || (1 + abs(hashint4(30 * i + j)) % 384),
                   'b', 'p' || (1 + abs(hashint4(30 * i + j)) % 384),
                   'c', 'm' || ((j + i) % 3),
                   'amp', mod(abs(hashint4(i + j)), 17)))
               FROM generate_series(1, 6) j
           ),
           'gauges', jsonb_build_object('g1', (i % 19) + 1, 'g2', ((i * 3) % 23) + 1)
       )
FROM generate_series(0, 16383) i;

CREATE INDEX recv_log ON receivers USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX wire_log ON dictionary USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX burst_col ON bursts USING sift_col (seq, receiver, stamp, retired, d1, d2, d3, d4, d5, payload)
WITH (key_order = 'receiver, stamp',
      paths = 'payload.native astext, payload.ticks[]{a astext, b astext, c astext, amp float8}, payload.gauges.* float8',
      buckets = 'payload.ticks[].amp: [6.0, 12.0]',
      preagg = 'off',
      track_changes = 'seq');
VACUUM (FREEZE, ANALYZE) bursts, dictionary, receivers;

CREATE FUNCTION pg_temp.make_two_month() RETURNS void LANGUAGE sql AS $$
    CREATE INDEX two_month ON bursts USING sift_preagg (receiver, date_trunc('month', stamp::timestamp))
    WITH (base = 'burst_col', unnest = 'payload.ticks', dims = 'circuit, socket',
          measures = 'avg(amp), count(amp), buckets(amp, 6.0, 12.0), per_fact', granularity = 'part',
          element_enum = 'c',
          list_lookup = 'receiver -> receivers(id, firmware) | dictionary(firmware, lead=a, pin=b) -> (circuit, socket) where circuit IS NOT NULL bypass payload.native')
    WHERE retired IS NULL;
$$;

CREATE FUNCTION pg_temp.make_two_day() RETURNS void LANGUAGE sql AS $$
    CREATE INDEX two_day ON bursts USING sift_preagg (receiver, stamp)
    WITH (base = 'burst_col', unnest = 'payload.ticks', dims = 'circuit, socket',
          measures = 'avg(amp), count(amp), buckets(amp, 6.0, 12.0), per_fact', granularity = 'part',
          element_enum = 'c',
          list_lookup = 'receiver -> receivers(id, firmware) | dictionary(firmware, lead=a, pin=b) -> (circuit, socket) where circuit IS NOT NULL bypass payload.native')
    WHERE retired IS NULL;
$$;

CREATE FUNCTION pg_temp.bytes_per_group(cube regclass, grain text) RETURNS numeric LANGUAGE sql AS $$
    SELECT pg_relation_size(cube)::numeric / count(DISTINCT (b.receiver, date_trunc(grain, b.stamp), t.a))
    FROM bursts b CROSS JOIN LATERAL jsonb_to_recordset(b.payload -> 'ticks') t(a text)
    WHERE b.retired IS NULL;
$$;

CREATE TEMP TABLE two_checks (
    scenario text PRIMARY KEY, rows_out int, diff int, stored int, streamed int, granules int, intermediate int, writes int
);

CREATE FUNCTION pg_temp.check_two(scenario text, lo date DEFAULT '2011-03-01', hi date DEFAULT '2013-12-31',
                                  axis_expr text DEFAULT '''r''::text')
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
    node jsonb;
    q text := format($query$
    WITH mux AS NOT MATERIALIZED (
        SELECT id, firmware, 'u'::text AS bank FROM receivers WHERE id <= 1
        UNION ALL
        SELECT id, firmware, 'v'::text FROM receivers WHERE id = 2
    ), events AS NOT MATERIALIZED (
        SELECT b.seq, b.receiver, b.payload, r.firmware, r.bank, %s AS axis
        FROM bursts b JOIN mux r ON r.id = b.receiver
        WHERE b.retired IS NULL AND b.stamp BETWEEN %L::date AND %L::date
    ), decoded AS NOT MATERIALIZED (
        SELECT e.seq, e.receiver, e.axis, e.bank, t.amp,
           CASE WHEN e.payload ? 'native' THEN t.a ELSE d.circuit END AS lane,
           CASE WHEN e.payload ? 'native' THEN t.b ELSE d.socket END AS tap
        FROM events e
        CROSS JOIN LATERAL jsonb_to_recordset(e.payload -> 'ticks') t(a text, b text, amp float8)
        LEFT JOIN LATERAL (
            SELECT circuit, socket FROM dictionary w
            WHERE w.firmware = e.firmware AND w.lead = t.a AND w.pin = t.b
              AND w.circuit IS NOT NULL AND NOT (e.payload ? 'native')
            LIMIT 1
        ) d ON true
    ), strata AS (
        SELECT seq, receiver, bank, axis, lane, tap, avg(amp) AS v, count(*) AS n
        FROM decoded WHERE lane IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
        UNION ALL
        SELECT seq, receiver, bank, axis, lane, NULL::text, avg(amp), count(*)
        FROM decoded WHERE lane IS NOT NULL GROUP BY 1, 2, 3, 4, 5
        UNION ALL
        SELECT seq, receiver, bank, axis, NULL::text, NULL::text, avg(amp), count(*)
        FROM decoded GROUP BY 1, 2, 3, 4
    )
    SELECT bank AS channel, receiver, axis, lane, tap, grouping(bank, receiver, tap) AS mask,
           round(avg(v)::numeric, 6) AS av, sum(n) AS ns, count(DISTINCT seq) AS pulses,
           count(DISTINCT receiver) AS recvs, count(DISTINCT seq) FILTER (WHERE v < 6) AS lo,
           count(DISTINCT seq) FILTER (WHERE v >= 12) AS hi
    FROM strata GROUP BY GROUPING SETS ((bank, receiver, axis, lane, tap), (bank, axis, lane, tap))
    $query$, axis_expr, lo, hi);
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE reference AS ' || q INTO plan;
    IF jsonb_path_exists(plan, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift")') THEN
        RAISE EXCEPTION 'Unexpected accelerated reference for %', scenario;
    END IF;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE actual AS ' || q INTO plan;
    node := jsonb_path_query_first(plan,
        'strict $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate" && @."Actual Loops" > 0)');
    IF node IS NULL THEN
        RAISE EXCEPTION 'Missing two-level execution for %', scenario;
    END IF;
    INSERT INTO two_checks
    SELECT scenario, (SELECT count(*) FROM actual), count(*),
           coalesce((node->>'Stored Preaggregate Arms')::int, 0),
           coalesce((node->>'Streamed Arms')::int, 0),
           coalesce((node->>'Pre-Aggregated Granules')::int, 0),
           coalesce((node->>'Intermediate Groups')::int, 0),
           coalesce((node->>'Temp Written Blocks')::int, 0)
    FROM ((TABLE actual EXCEPT ALL TABLE reference) UNION ALL (TABLE reference EXCEPT ALL TABLE actual)) delta;
    DROP TABLE actual, reference;
END
$$;

-- 1 & 2. Multi-arm mapped-list: monthly alone, month + day, day alone, day + month, month restored,
--        plus partial-month negative control without daily cube and daily hit when present.
DO $run$
BEGIN
    PERFORM pg_temp.make_two_month();
    PERFORM pg_temp.check_two('1_month_full');
    PERFORM pg_temp.check_two('1b_month_partial_declined', '2011-04-10', '2011-05-15');
    PERFORM pg_temp.make_two_day();
    IF pg_temp.bytes_per_group('two_day', 'day') > 1.5 * pg_temp.bytes_per_group('two_month', 'month') THEN
        RAISE EXCEPTION 'Daily cube bytes per group (%) exceed 1.5x monthly (%)',
            pg_temp.bytes_per_group('two_day', 'day'), pg_temp.bytes_per_group('two_month', 'month');
    END IF;
    PERFORM pg_temp.check_two('2_month_plus_day_full');
    PERFORM pg_temp.check_two('2b_month_plus_day_partial', '2011-04-10', '2011-05-15');
    DROP INDEX two_month;
    PERFORM pg_temp.check_two('3_day_only_full');
    PERFORM pg_temp.make_two_month();
    PERFORM pg_temp.check_two('4_day_plus_month_full');
    DROP INDEX two_day;
    PERFORM pg_temp.check_two('5_month_restored');
END
$run$;

SELECT scenario, rows_out > 0 AS nonempty, diff = 0 AS parity, stored, granules > 0 AS has_stored,
       intermediate = 0 AS zero_inter, writes = 0 AS zero_writes
FROM two_checks ORDER BY scenario;

DO $$
BEGIN
    IF (SELECT count(*) FROM two_checks WHERE rows_out > 0 AND diff = 0) <> 7 THEN
        RAISE EXCEPTION 'Exact PG parity required across all multi-arm scenarios';
    END IF;
    IF EXISTS (SELECT FROM two_checks WHERE scenario IN ('1_month_full', '5_month_restored')
               AND (stored <> 3 OR granules = 0 OR intermediate <> 0 OR writes <> 0)) THEN
        RAISE EXCEPTION 'Monthly cube alone must cover all 3 arms with zero intermediate groups';
    END IF;
    IF EXISTS (SELECT FROM two_checks WHERE scenario = '1b_month_partial_declined' AND stored <> 0) THEN
        RAISE EXCEPTION 'Monthly cube alone must decline unaligned partial-month window';
    END IF;
    IF EXISTS (SELECT FROM two_checks WHERE scenario = '2b_month_plus_day_partial' AND (stored = 0 OR granules = 0)) THEN
        RAISE EXCEPTION 'Partial-month window must use daily cube when present alongside monthly';
    END IF;
    -- A receiver-day holds about four bursts, so the daily lane rollup averages under two bursts a cell and is left
    -- out: the lane arm reads rows while the other two arms stay stored. The monthly rollups fold and keep all 3.
    IF EXISTS (SELECT FROM two_checks WHERE scenario IN ('2b_month_plus_day_partial', '3_day_only_full') AND stored <> 2) THEN
        RAISE EXCEPTION 'Daily cube must leave out the lane rollup that folds nothing and store the other two arms';
    END IF;
END
$$;

\if :{?strict}
DO $$
BEGIN
    IF EXISTS (SELECT FROM two_checks WHERE scenario IN ('2_month_plus_day_full', '4_day_plus_month_full')
               AND (stored <> 3 OR granules = 0 OR intermediate <> 0 OR writes <> 0)) THEN
        RAISE EXCEPTION 'Adding daily cube must preserve 100%% monthly coverage in both creation orders';
    END IF;
END
$$;
\endif

DROP INDEX two_month;

-- 3. Single-arm mapped-list (map_preagg): compact monthly vs daily vs wide 1:1 daily vs raw.
CREATE FUNCTION pg_temp.check_map(label text, q text)
RETURNS TABLE (tag text, chosen text, stored int, scanned int, parity boolean)
LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
    node jsonb;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE ref_map AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE act_map AS ' || q INTO plan;
    node := jsonb_path_query_first(plan, 'lax $.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    tag := label;
    chosen := coalesce(node->>'Derived Index', 'none');
    stored := coalesce((node #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0);
    scanned := coalesce((node #>> '{Sift,Granules,Scanned}')::int, 0);
    SELECT EXISTS (TABLE ref_map) AND NOT EXISTS (
        (TABLE act_map EXCEPT ALL TABLE ref_map) UNION ALL (TABLE ref_map EXCEPT ALL TABLE act_map)
    ) INTO parity;
    DROP TABLE act_map, ref_map;
    RETURN NEXT;
END
$$;

CREATE INDEX map_month ON bursts USING sift_preagg (receiver, date_trunc('month', stamp::timestamp))
WITH (base = 'burst_col', unnest = 'payload.gauges.*', measures = 'avg(value), count(value)',
      granularity = 'part', refresh = 'manual') WHERE retired IS NULL;

CREATE INDEX map_day ON bursts USING sift_preagg (receiver, stamp)
WITH (base = 'burst_col', unnest = 'payload.gauges.*', measures = 'avg(value), count(value)',
      granularity = 'part', refresh = 'manual') WHERE retired IS NULL;

-- Wide 8-dim 1:1 daily cube whose decode work exceeds raw scan cost.
CREATE INDEX map_day_wide ON bursts USING sift_preagg (receiver, stamp, d1, d2, d3, d4, d5)
WITH (base = 'burst_col', unnest = 'payload.gauges.*', measures = 'avg(value), count(value)',
      granularity = 'part', refresh = 'manual') WHERE retired IS NULL;

CREATE TEMP TABLE map_checks (
    tag text, chosen text, stored int, scanned int, parity boolean
);

-- 3a. Aligned full-year picks compact monthly; partial-month & day-grouped pick compact daily.
INSERT INTO map_checks
SELECT * FROM pg_temp.check_map('map_aligned_month_wins', $$
    SELECT g.key, round(avg((g.value #>> '{}')::float8)::numeric, 6), count(*)
    FROM bursts b CROSS JOIN LATERAL jsonb_each(b.payload -> 'gauges') g
    WHERE b.retired IS NULL AND b.stamp BETWEEN '2011-03-01' AND '2013-02-28'
    GROUP BY 1
$$);

INSERT INTO map_checks
SELECT * FROM pg_temp.check_map('map_partial_uses_day', $$
    SELECT g.key, round(avg((g.value #>> '{}')::float8)::numeric, 6), count(*)
    FROM bursts b CROSS JOIN LATERAL jsonb_each(b.payload -> 'gauges') g
    WHERE b.retired IS NULL AND b.stamp BETWEEN '2011-04-10' AND '2011-05-15'
    GROUP BY 1
$$);

INSERT INTO map_checks
SELECT * FROM pg_temp.check_map('map_day_grouped_uses_day', $$
    SELECT b.stamp, g.key, round(avg((g.value #>> '{}')::float8)::numeric, 6), count(*)
    FROM bursts b CROSS JOIN LATERAL jsonb_each(b.payload -> 'gauges') g
    WHERE b.retired IS NULL AND b.stamp BETWEEN '2011-04-01' AND '2011-04-30'
    GROUP BY 1, 2
$$);

-- 3b. Drop compact monthly & compact daily: wide 1:1 daily cube is rejected in favor of raw!
DROP INDEX map_month, map_day;

INSERT INTO map_checks
SELECT * FROM pg_temp.check_map('map_wide_daily_rejected_to_raw', $$
    SELECT g.key, round(avg((g.value #>> '{}')::float8)::numeric, 6), count(*)
    FROM bursts b CROSS JOIN LATERAL jsonb_each(b.payload -> 'gauges') g
    WHERE b.retired IS NULL AND b.stamp BETWEEN '2011-03-01' AND '2013-02-28'
    GROUP BY 1
$$);

DROP INDEX map_day_wide;

-- 4. Dirty-unit negative control: sparse DML without refresh preserves exact PG parity
--    and never serves stale stored data.
CREATE INDEX map_month_dirty ON bursts USING sift_preagg (receiver, date_trunc('month', stamp::timestamp))
WITH (base = 'burst_col', unnest = 'payload.gauges.*', measures = 'avg(value), count(value)',
      granularity = 'part', refresh = 'manual') WHERE retired IS NULL;

UPDATE bursts SET payload = jsonb_set(payload, '{gauges,g1}', '999'::jsonb) WHERE seq = 42;

INSERT INTO map_checks
SELECT * FROM pg_temp.check_map('map_dirty_unit_no_stale', $$
    SELECT g.key, round(avg((g.value #>> '{}')::float8)::numeric, 6), count(*)
    FROM bursts b CROSS JOIN LATERAL jsonb_each(b.payload -> 'gauges') g
    WHERE b.retired IS NULL AND b.stamp BETWEEN '2011-03-01' AND '2013-02-28'
    GROUP BY 1
$$);

SELECT tag, chosen, stored > 0 AS hit_stored, scanned > 0 AS hit_raw, parity
FROM map_checks ORDER BY tag COLLATE "C";

DO $$
BEGIN
    IF EXISTS (SELECT FROM map_checks WHERE NOT parity) THEN
        RAISE EXCEPTION 'Exact PG parity failed on single-arm map_checks';
    END IF;
    IF EXISTS (SELECT FROM map_checks WHERE tag = 'map_aligned_month_wins' AND (chosen <> 'map_month' OR stored = 0 OR scanned <> 0)) THEN
        RAISE EXCEPTION 'Aligned full-year single-arm query must select compact map_month with zero raw scans';
    END IF;
    IF EXISTS (SELECT FROM map_checks WHERE tag IN ('map_partial_uses_day', 'map_day_grouped_uses_day') AND (chosen <> 'map_day' OR stored = 0 OR scanned <> 0)) THEN
        RAISE EXCEPTION 'Partial-month and day-grouped queries must select map_day with zero raw scans';
    END IF;
    IF EXISTS (SELECT FROM map_checks WHERE tag = 'map_wide_daily_rejected_to_raw' AND (stored <> 0 OR scanned = 0)) THEN
        RAISE EXCEPTION 'Overly wide 1:1 daily cube must be rejected in favor of raw';
    END IF;
    IF EXISTS (SELECT FROM map_checks WHERE tag = 'map_dirty_unit_no_stale' AND scanned = 0) THEN
        RAISE EXCEPTION 'Dirty unit without refresh must fall back to raw and never serve stale data';
    END IF;
END
$$;

DROP INDEX map_month_dirty;
DROP TABLE map_checks, two_checks, bursts, dictionary, receivers;
DROP FUNCTION pg_temp.check_map(text, text), pg_temp.check_two(text, date, date, text),
              pg_temp.make_two_month(), pg_temp.make_two_day();
RESET sift.async_maintenance;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET maintenance_work_mem;
RESET work_mem;
RESET hash_mem_multiplier;
RESET jit;
RESET timezone;
