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
CREATE TEMP TABLE receivers (id int PRIMARY KEY, firmware text NOT NULL);
CREATE TEMP TABLE dictionary (
    id int PRIMARY KEY, firmware text, lead text, pin text, circuit text, socket text,
    UNIQUE (firmware, lead, pin)
);
CREATE TEMP TABLE bursts (
    seq int PRIMARY KEY, receiver int NOT NULL, stamp date NOT NULL, bus int NOT NULL, payload jsonb NOT NULL
);
INSERT INTO receivers SELECT i, 'v' || i % 2 FROM generate_series(1, 6) i;
INSERT INTO dictionary
SELECT 3 * j + i, 'v' || j, 'w' || i, 'p' || i, 'c' || j, 's' || i
FROM generate_series(0, 1) j CROSS JOIN generate_series(1, 3) i;
INSERT INTO bursts
SELECT i, 1 + i % 6, DATE '2011-03-01' + (i / 6) % 92, i / 552 % 3,
       jsonb_build_object('ticks', jsonb_build_array(
           jsonb_build_object('a', 'w' || (1 + i % 3), 'b', 'p' || (1 + i % 3), 'amp', i % 17),
           jsonb_build_object('a', 'w2', 'b', 'p2', 'amp', 2 + i % 19)
       )) || CASE WHEN i % 13 = 0 THEN '{"native":true}'::jsonb ELSE '{}'::jsonb END
FROM generate_series(0, 8191) i;
CREATE INDEX recv_log ON receivers USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX wire_log ON dictionary USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX burst_col ON bursts USING sift_col (seq, receiver, stamp, bus, payload)
WITH (key_order = 'receiver, stamp', paths = 'payload.native astext, payload.ticks[]{a astext, b astext, amp float8}', preagg = 'off');
VACUUM (FREEZE, ANALYZE) bursts, dictionary, receivers;

CREATE FUNCTION pg_temp.cube(idx text, grain text, labels text, layout text, extra text DEFAULT '')
RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    EXECUTE format($ddl$
        CREATE INDEX %I ON bursts USING sift_preagg (receiver, %s%s)
        WITH (base = 'burst_col', unnest = 'payload.ticks', dims = %L,
              measures = 'avg(amp), count(amp), per_fact', granularity = %L,
              list_lookup = 'receiver -> receivers(id, firmware) | dictionary(firmware, lead=a, pin=b) -> (circuit, socket) where circuit IS NOT NULL bypass payload.native')
    $ddl$, idx, grain, extra, labels, layout);
END
$$;

CREATE FUNCTION pg_temp.report(lo date, hi date, axis text, binding text DEFAULT 'NOT MATERIALIZED')
RETURNS text LANGUAGE sql AS $$
SELECT format($q$
    WITH events AS NOT MATERIALIZED (
        SELECT b.seq, b.receiver, b.payload, r.firmware, %s AS axis
        FROM bursts b JOIN receivers r ON r.id = b.receiver
        WHERE b.stamp BETWEEN %L AND %L
    ), decoded AS %s (
        SELECT e.seq, e.receiver, e.axis, t.amp,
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
        SELECT seq, receiver, axis, lane, tap, avg(amp) AS v, count(*) AS n
        FROM decoded WHERE lane IS NOT NULL GROUP BY 1, 2, 3, 4, 5
        UNION ALL
        SELECT seq, receiver, axis, lane, NULL::text, avg(amp), count(*)
        FROM decoded WHERE lane IS NOT NULL GROUP BY 1, 2, 3, 4
        UNION ALL
        SELECT seq, receiver, axis, NULL::text, NULL::text, avg(amp), count(*)
        FROM decoded GROUP BY 1, 2, 3
    )
    SELECT axis, lane, tap, avg(v) AS mean, sum(n) AS samples, count(*) AS bursts
    FROM strata GROUP BY 1, 2, 3
$q$, axis, lo, hi, binding)
$$;

CREATE TEMP TABLE measurements (
    layout text, scenario text, parity boolean, arms integer, streamed integer,
    scanned integer, stored integer, visits integer, bytes bigint
);

CREATE FUNCTION pg_temp.measure(layout_name text, sample text, q text)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    report jsonb;
    layer jsonb;
    work jsonb;
BEGIN
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE reference AS ' || q INTO report;
    IF jsonb_path_exists(report, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift")') THEN
        RAISE EXCEPTION 'unexpected accelerated reference';
    END IF;
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, BUFFERS, FORMAT JSON) CREATE TEMP TABLE actual AS ' || q INTO report;
    layer := jsonb_path_query_first(report, 'strict $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
    work := layer->'Sift'->'Granules';
    INSERT INTO measurements
    SELECT layout_name, sample,
           EXISTS (TABLE reference) AND NOT EXISTS (
                (TABLE actual EXCEPT ALL TABLE reference) UNION ALL (TABLE reference EXCEPT ALL TABLE actual)
           ),
           coalesce((layer->>'Stored Preaggregate Arms')::int, 0),
           coalesce((layer->>'Streamed Arms')::int, 0),
           (work->>'Scanned')::int, (work->>'Answered From Stored Aggregates')::int,
           (report #>> '{0,Plan,Local Hit Blocks}')::int + (report #>> '{0,Plan,Local Read Blocks}')::int,
           (SELECT coalesce(sum(pg_relation_size(indexrelid)), 0)
            FROM pg_index WHERE indrelid = 'bursts'::regclass AND indexrelid::regclass::text LIKE 'wire_%');
    DROP TABLE actual, reference;
END
$$;

DO $run$
DECLARE
    mon text := 'date_trunc(''month'', stamp::timestamp)';
    axis text := 'date_trunc(''month'', b.stamp::timestamp)::date';
    grain text;
    layout text;
BEGIN
    FOREACH layout IN ARRAY ARRAY['plain', 'first', 'pair', 'both', 'bus', 'day', 'day_expr', 'fine', 'combined'] LOOP
        IF layout IN ('first','both') THEN
            PERFORM pg_temp.cube('wire_one', mon, 'circuit', 'part');
        END IF;
        IF layout IN ('pair','both','bus','combined') THEN
            PERFORM pg_temp.cube('wire_two', mon, 'circuit, socket', 'part',
                                 CASE WHEN layout = 'bus' THEN ', bus' ELSE '' END);
        END IF;
        IF layout IN ('day','day_expr','fine','combined') THEN
            grain := CASE WHEN layout = 'day_expr' THEN 'date_trunc(''day'', stamp::timestamp)' ELSE 'stamp' END;
            PERFORM pg_temp.cube('wire_day', grain, 'circuit, socket',
                                 CASE WHEN layout = 'fine' THEN 'granule' ELSE 'part' END);
        END IF;
        PERFORM pg_temp.measure(layout, 'aligned', pg_temp.report('2011-04-01', '2011-04-30', axis));
        PERFORM pg_temp.measure(layout, 'partial', pg_temp.report('2011-03-12', '2011-04-11', axis));
        IF layout IN ('pair','bus','day','fine') THEN
            PERFORM pg_temp.measure(layout, 'bus', pg_temp.report('2011-04-01', '2011-04-30', 'b.bus'));
            PERFORM pg_temp.measure(layout, 'day', pg_temp.report('2011-04-01', '2011-04-30', 'b.stamp'));
            PERFORM pg_temp.measure(layout, 'shared', pg_temp.report('2011-04-01', '2011-04-30', axis, 'MATERIALIZED'));
        END IF;
        IF layout IN ('day', 'day_expr', 'fine', 'combined') THEN
            PERFORM pg_temp.measure(layout, 'day cast', pg_temp.report('2011-04-01', '2011-04-30',
                                    'date_trunc(''day'', b.stamp::timestamp)::date'));
            PERFORM pg_temp.measure(layout, 'week cast', pg_temp.report('2011-04-01', '2011-04-30',
                                    'date_trunc(''week'', b.stamp::timestamp)::date'));
        END IF;
        IF layout IN ('pair','bus','combined') THEN
            PERFORM pg_temp.measure(layout, 'bus subset', replace(pg_temp.report('2011-04-01','2011-04-30',axis),
                                  'WHERE b.stamp', 'WHERE b.bus = 1 AND b.stamp'));
        END IF;
        IF layout IN ('day','day_expr','combined') THEN
            PERFORM pg_temp.measure(layout, 'shifted day', replace(
                pg_temp.report('2011-04-01', '2011-04-30', 'date_trunc(''day'', b.stamp)::date'),
                '), decoded AS',
                $branch$ UNION ALL
                    SELECT b.seq, b.receiver, b.payload, r.firmware,
                           (date_trunc('day', b.stamp)::date + interval '1 month')::date AS axis
                    FROM bursts b JOIN receivers r ON r.id = b.receiver
                    WHERE b.stamp BETWEEN DATE '2011-03-01' AND DATE '2011-03-31'
                ), decoded AS$branch$
            ));
        END IF;
        DROP INDEX IF EXISTS wire_one, wire_two, wire_day;
    END LOOP;
END
$run$;

CREATE TEMP VIEW coverage AS
SELECT count(*) AS cases,
       bool_and(parity) AS same_rows,
       bool_and(arms = 3 AND stored > 0 AND scanned = 0)
           FILTER (WHERE scenario = 'aligned' AND layout NOT IN ('plain', 'first')) AS full_windows,
       bool_and(arms = 3 AND stored > 0 AND scanned = 0)
           FILTER (WHERE scenario = 'partial' AND layout IN ('day', 'day_expr', 'fine', 'combined')) AS cut_windows,
       bool_and(arms = 3) FILTER (WHERE scenario IN ('bus', 'bus subset') AND layout = 'bus') AS bus_key,
       bool_and(arms = 3) FILTER (WHERE scenario IN ('day', 'day cast', 'week cast')
                                   AND layout IN ('day','day_expr','fine','combined')) AS day_keys,
       bool_and(streamed = 3 OR arms = 3) FILTER (WHERE scenario = 'partial' AND layout = 'pair') AS streamed_or_covered,
       bool_and(arms = 3) FILTER (WHERE scenario = 'shifted day') AS shifted_covered,
       bool_and(arms = 3) FILTER (WHERE scenario = 'shared') AS shared_covered
FROM measurements;

SELECT cases, same_rows, full_windows, cut_windows, bus_key, day_keys, streamed_or_covered FROM coverage;
SELECT p.bytes < b.bytes AS leaner, p.stored = b.stored AS same_work,
       p.arms = 3 AND c.arms >= 1 AS lower_levels_served
FROM measurements p JOIN measurements b USING (scenario) JOIN measurements c USING (scenario)
WHERE p.layout = 'pair' AND b.layout = 'both' AND c.layout = 'first' AND p.scenario = 'aligned';

DO $check$
BEGIN
    IF NOT EXISTS (
        SELECT FROM coverage WHERE cases = 44 AND same_rows AND full_windows AND cut_windows
                              AND bus_key AND day_keys AND streamed_or_covered
    ) OR NOT EXISTS (
        SELECT FROM measurements p JOIN measurements b USING (scenario)
        WHERE p.layout = 'pair' AND b.layout = 'both' AND p.scenario = 'aligned'
          AND p.bytes < b.bytes AND p.stored = b.stored
    ) THEN
        RAISE EXCEPTION 'Check lookup folding, key coverage and per-burst values against the ordinary executor';
    END IF;
END
$check$;

\if :{?diagnostics}
SELECT * FROM measurements ORDER BY layout COLLATE "C", scenario COLLATE "C";
SELECT shifted_covered, shared_covered FROM coverage;
\endif
SELECT (shifted_covered AND shared_covered) IS NOT TRUE AS gaps FROM coverage \gset
DROP VIEW coverage;
DROP TABLE measurements, bursts, dictionary, receivers;
DROP FUNCTION pg_temp.measure(text,text,text), pg_temp.report(date,date,text,text),
              pg_temp.cube(text,text,text,text,text);
RESET sift.async_maintenance;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET jit;
RESET timezone;
\if :{?strict}
\if :strict
\if :gaps
DO $$ BEGIN RAISE EXCEPTION 'Bind the daily key through shifted branches and share decoded inputs across all three arms'; END $$;
\endif
\endif
\endif
\unset gaps
