SET client_min_messages = error;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname='pg_sift') AS needs_extension \gset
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
SET work_mem = '2MB';
SET hash_mem_multiplier = 2;

CREATE TEMP TABLE banks (label text PRIMARY KEY);
INSERT INTO banks VALUES ('u'), ('v'), ('x');
CREATE TEMP TABLE receivers (id int PRIMARY KEY, firmware text NOT NULL);
CREATE TEMP TABLE dictionary (
    id int PRIMARY KEY, firmware text, lead text, pin text, circuit text, socket text,
    UNIQUE (firmware, lead, pin)
);
CREATE TEMP TABLE bursts (
    seq int PRIMARY KEY, receiver int NOT NULL, stamp date NOT NULL, payload jsonb NOT NULL
);
INSERT INTO receivers SELECT i, 'v' || i % 2 FROM generate_series(1, 6) i;
INSERT INTO dictionary
SELECT 3 * j + i, 'v' || j, 'w' || i, 'p' || i, 'c' || j, 's' || i
FROM generate_series(0, 1) j CROSS JOIN generate_series(1, 3) i;
INSERT INTO bursts
SELECT i, 1 + i % 6, DATE '2011-03-01' + (i / 6) % 92,
       jsonb_build_object('ticks', jsonb_build_array(
           jsonb_build_object('a', 'w' || (1 + i % 3), 'b', 'p' || (1 + i % 3), 'amp', i % 17),
           jsonb_build_object('a', 'w2', 'b', 'p2', 'amp', 2 + i % 19)
       )) || CASE WHEN i % 13 = 0 THEN '{"native":true}'::jsonb ELSE '{}'::jsonb END
FROM generate_series(0, 8191) i;
CREATE INDEX recv_log ON receivers USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX wire_log ON dictionary USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX burst_col ON bursts USING sift_col (seq, receiver, stamp, payload)
WITH (key_order = 'receiver, stamp', paths = 'payload.native astext, payload.ticks[]{a astext, b astext, amp float8}', buckets = 'payload.ticks[].amp: [6.0, 12.0]', preagg = 'off');
VACUUM (FREEZE, ANALYZE) bursts, dictionary, receivers, banks;

CREATE FUNCTION pg_temp.mapped_cube() RETURNS void LANGUAGE sql AS $$
    CREATE INDEX mapped ON bursts USING sift_preagg (receiver, date_trunc('month', stamp::timestamp))
    WITH (base = 'burst_col', unnest = 'payload.ticks', dims = 'circuit, socket',
          measures = 'avg(amp), count(amp), buckets(amp, 6.0, 12.0), per_fact', granularity = 'part',
          list_lookup = 'receiver -> receivers(id, firmware) | dictionary(firmware, lead=a, pin=b) -> (circuit, socket) where circuit IS NOT NULL bypass payload.native');
$$;

CREATE TEMP TABLE checks (
    scenario text PRIMARY KEY, rows_out int, diff int, stored int, streamed int, granules int, intermediate int, writes int
);

CREATE FUNCTION pg_temp.exercise(scenario text, sets text, cut int DEFAULT 3, tag text DEFAULT 'v',
                                 plain boolean DEFAULT false, spine boolean DEFAULT false)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
    node jsonb;
    q text := format($query$
    WITH mux AS NOT MATERIALIZED (
        SELECT id, firmware, 'u'::text AS bank FROM receivers WHERE id < 5
        UNION ALL
        SELECT id, firmware, %L::text FROM receivers WHERE id > %s
    ), events AS NOT MATERIALIZED (
        SELECT b.seq, b.receiver, b.payload, r.firmware, r.bank, date_trunc('month', b.stamp::timestamp)::date AS axis
        FROM bursts b JOIN mux r ON r.id = b.receiver
        WHERE b.stamp BETWEEN '2011-03-01' AND '2011-05-31'
    ), decoded AS NOT MATERIALIZED (
        SELECT e.seq, e.receiver, e.axis, e.bank, t.amp, %s
        FROM events e
        CROSS JOIN LATERAL jsonb_to_recordset(e.payload -> 'ticks') t(a text, b text, amp float8)
        %s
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
    SELECT %5$s AS channel, receiver, axis, lane, tap, grouping(%5$s, receiver, tap) AS mask,
           round(avg(v)::numeric, 6) AS av, sum(n) AS ns, count(DISTINCT seq) AS pulses,
           count(DISTINCT receiver) AS recvs, count(DISTINCT seq) FILTER (WHERE v < 6) AS lo,
           count(DISTINCT seq) FILTER (WHERE v >= 12) AS hi
    FROM %6$s GROUP BY GROUPING SETS (%7$s)
    $query$, tag, cut,
    CASE WHEN plain THEN 't.a AS lane, t.b AS tap' ELSE $keys$
        CASE WHEN e.payload ? 'native' THEN t.a ELSE d.circuit END AS lane,
        CASE WHEN e.payload ? 'native' THEN t.b ELSE d.socket END AS tap
    $keys$ END,
    CASE WHEN plain THEN '' ELSE $lookup$
        LEFT JOIN LATERAL (
            SELECT circuit, socket FROM dictionary w
            WHERE w.firmware = e.firmware AND w.lead = t.a AND w.pin = t.b
              AND w.circuit IS NOT NULL AND NOT (e.payload ? 'native')
            LIMIT 1
        ) d ON true
    $lookup$ END,
    CASE WHEN spine THEN 'label' ELSE 'bank' END,
    CASE WHEN spine THEN 'banks LEFT JOIN strata ON label = bank' ELSE 'strata' END, sets);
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
    INSERT INTO checks
    SELECT scenario, (SELECT count(*) FROM actual), count(*),
           coalesce((node->>'Stored Preaggregate Arms')::int, 0),
           coalesce((node->>'Streamed Arms')::int, 0),
           coalesce((node->>'Pre-Aggregated Granules')::int, 0),
           (node->>'Intermediate Groups')::int, (node->>'Temp Written Blocks')::int
    FROM ((TABLE actual EXCEPT ALL TABLE reference) UNION ALL (TABLE reference EXCEPT ALL TABLE actual)) delta;
    DROP TABLE actual, reference;
END
$$;

DO $run$
DECLARE
    pair text := '(bank, receiver, axis, lane, tap), (bank, axis, lane, tap)';
    layout text;
    quartet text := pair || ', (receiver, axis, lane, tap), (axis, lane, tap)';
BEGIN
    PERFORM pg_temp.mapped_cube();
    PERFORM pg_temp.exercise('overlap', pair);
    PERFORM pg_temp.exercise('disjoint', quartet, cut => 4);
    PERFORM pg_temp.exercise('merge banks', quartet);
    PERFORM pg_temp.exercise('merge taps', '(bank, receiver, axis, lane, tap), (bank, axis, lane)');
    PERFORM pg_temp.exercise('duplicate membership', pair, tag => 'u');
    PERFORM pg_temp.exercise('repeated set', pair || ', (bank, axis, lane, tap)');
    PERFORM pg_temp.exercise('empty bank', replace(pair, 'bank', 'label'), spine => true);
    DROP INDEX mapped;
    FOREACH layout IN ARRAY ARRAY['part', 'granule'] LOOP
        EXECUTE format($ddl$
            CREATE INDEX direct ON bursts USING sift_preagg (receiver, date_trunc('month', stamp::timestamp))
                WITH (base = 'burst_col', unnest = 'payload.ticks', dims = 'a, b',
                      measures = 'avg(amp), count(amp), buckets(amp, 6.0, 12.0), per_fact', granularity = %L)
        $ddl$, layout);
        PERFORM pg_temp.exercise('plain ' || layout, pair, plain => true);
        DROP INDEX direct;
    END LOOP;
    UPDATE dictionary SET socket = NULL WHERE id = 4;
END
$run$;
VACUUM (FREEZE, ANALYZE) dictionary;
DO $run$
BEGIN
    PERFORM pg_temp.mapped_cube();
    PERFORM pg_temp.exercise('null collision', '(bank, receiver, axis, lane, tap), (bank, axis, lane, tap)');
END
$run$;

\if :{?diagnostics}
SELECT * FROM checks ORDER BY scenario COLLATE "C";
\endif
SELECT count(*) AS cases, bool_and(rows_out > 0 AND diff = 0) AS exact,
       bool_and(stored = 3 AND intermediate = 0 AND writes = 0)
           FILTER (WHERE scenario IN ('overlap', 'disjoint', 'repeated set', 'plain part', 'plain granule')) AS fully_stored,
       bool_and(stored = 3 AND intermediate = 1 AND writes = 0)
           FILTER (WHERE scenario = 'empty bank') AS spine,
       bool_and(streamed = 3 AND stored = 0 AND intermediate > 0)
           FILTER (WHERE scenario = 'merge banks') AS unproven_membership,
       bool_and(stored < 3 AND intermediate > 0)
           FILTER (WHERE scenario = 'merge taps') AS unproven_key,
       bool_and(stored = 3 AND intermediate > 0 AND granules > 0
                AND granules < (SELECT granules FROM checks WHERE scenario = 'overlap'))
           FILTER (WHERE scenario = 'null collision') AS mixed
FROM checks;

DROP TABLE checks, bursts, dictionary, receivers, banks;
DROP FUNCTION pg_temp.exercise(text,text,int,text,boolean,boolean), pg_temp.mapped_cube();
RESET sift.async_maintenance;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET work_mem;
RESET hash_mem_multiplier;
RESET jit;
RESET timezone;
