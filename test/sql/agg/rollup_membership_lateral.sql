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
SET random_page_cost = 3.6;
SET timezone = 'UTC';
SET sift.async_maintenance = off;
SET work_mem = '64MB';
SET hash_mem_multiplier = 2;

CREATE TEMP TABLE memberships (receiver int NOT NULL, band int);
INSERT INTO memberships SELECT i, (i-1)/9 FROM generate_series(1, 40) i;
CREATE TEMP TABLE receivers (id int PRIMARY KEY, firmware text NOT NULL);
CREATE TEMP TABLE dictionary (
    id int PRIMARY KEY, firmware text, lead text, pin text, circuit text, socket text,
    UNIQUE (firmware, lead, pin)
);
CREATE TEMP TABLE bursts (
    seq int PRIMARY KEY, receiver int NOT NULL, stamp date NOT NULL, retired date, active boolean NOT NULL, payload jsonb NOT NULL
);
INSERT INTO receivers SELECT i, 'v' || i % 2 FROM generate_series(1, 40) i;
INSERT INTO dictionary
SELECT 384 * j + i, 'v' || j, 'w' || i, 'p' || i, 'c' || (i % 61), 's' || i
FROM generate_series(0, 1) j CROSS JOIN generate_series(1, 384) i;
INSERT INTO bursts
SELECT i, 1 + i % 40, DATE '2011-03-01' + (i / 6) % 730,
       NULL, i % 7 <> 0, jsonb_build_object('ticks', (SELECT jsonb_agg(jsonb_build_object(
        'a', 'w' || (1 + abs(hashint4(30 * i + j)) % 384),
        'b', 'p' || (1 + abs(hashint4(30 * i + j)) % 384),
        'c', 'm' || ((j + i) % 3), 'amp', mod(abs(hashint4(i + j)), 17)))
        FROM generate_series(1, 4) j))
FROM generate_series(0, 16383) i;
CREATE INDEX recv_log ON receivers USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX wire_log ON dictionary USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX burst_col ON bursts USING sift_col (seq, receiver, stamp, retired, payload)
WITH (key_order = 'receiver, stamp', paths = 'payload.native astext, payload.ticks[]{a astext, b astext, c astext, amp float8}', buckets = 'payload.ticks[].amp: [6.0, 12.0]', preagg = 'basic');
VACUUM (FREEZE, ANALYZE) bursts, dictionary, receivers, memberships;


CREATE TEMP TABLE checks (
    variant text PRIMARY KEY, rows_out int, diff int, pk_plans int, pk_probes int, dict_probes int, sift_nodes int, writes int
);

DO $run$
DECLARE
    plan jsonb;
    variant text;
    q text := $query$
    WITH mux AS %s MATERIALIZED (
        SELECT id, firmware, 'u'::text AS bank FROM receivers WHERE id IN (SELECT receiver FROM memberships WHERE band = 0)
    ), spans(axis, span) AS (
        VALUES ('u'::text, daterange('2011-03-01', '2012-03-01')),
               ('v'::text, daterange('2012-03-01', '2013-03-01'))
    ), chosen AS MATERIALIZED (
        SELECT b.seq, s.axis FROM bursts b
        JOIN spans s ON b.stamp <@ s.span
        JOIN mux r ON r.id = b.receiver
        CROSS JOIN LATERAL jsonb_to_recordset(b.payload -> 'ticks') t(a text, b text, amp float8)
        LEFT JOIN LATERAL (
            SELECT circuit FROM dictionary w
            WHERE w.firmware = r.firmware AND w.lead = t.a AND w.pin = t.b
              AND w.circuit IS NOT NULL AND NOT (b.payload ? 'native')
            LIMIT 1
        ) d ON true
        WHERE b.retired IS NULL AND b.stamp BETWEEN '2011-03-01' AND '2013-02-28'
          AND CASE WHEN b.payload ? 'native' THEN t.a ELSE d.circuit END = 'c1'
        GROUP BY b.seq, s.axis HAVING count(*) > 0
    ), events AS NOT MATERIALIZED (
        SELECT b.seq, b.receiver, b.payload, r.firmware, r.bank, s.axis
        FROM bursts b JOIN mux r ON r.id = b.receiver
        JOIN spans s ON b.stamp <@ s.span
        WHERE b.retired IS NULL AND b.stamp BETWEEN '2011-03-01' AND '2013-02-28'
          AND b.seq IN (SELECT seq FROM chosen)
    ), decoded AS NOT MATERIALIZED (
        SELECT e.seq, e.receiver, e.axis, e.bank, r.amp,r.lane,r.tap FROM events e CROSS JOIN LATERAL (SELECT t.amp,
           CASE WHEN e.payload ? 'native' THEN t.a ELSE d.circuit END AS lane,
           CASE WHEN e.payload ? 'native' THEN t.b ELSE d.socket END AS tap
        FROM LATERAL jsonb_to_recordset(e.payload -> 'ticks') t(a text, b text, amp float8)
        LEFT JOIN LATERAL (
            SELECT circuit, socket FROM dictionary w
            WHERE w.firmware = e.firmware AND w.lead = t.a AND w.pin = t.b
              AND w.circuit IS NOT NULL AND NOT (e.payload ? 'native')
            LIMIT 1
        ) d ON true
        ) r
    ), strata AS (
        SELECT seq, receiver, bank, axis, lane, tap, avg(amp) AS v, count(*) AS n
        FROM decoded WHERE lane IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
        UNION ALL
        SELECT seq, receiver, bank, axis, lane, NULL::text, avg(amp), count(*)
        FROM decoded WHERE lane IS NOT NULL GROUP BY 1, 2, 3, 4, 5
        UNION ALL
        SELECT seq, receiver, bank, axis, NULL::text, NULL::text, avg(amp), count(*)
        FROM decoded GROUP BY 1, 2, 3, 4
    ), grouped AS (
    SELECT bank AS channel, receiver, axis, lane, tap, grouping(bank, receiver, tap) AS mask,
           round(avg(v)::numeric, 6) AS av, sum(n) AS ns, count(DISTINCT seq) AS pulses,
           count(DISTINCT receiver) AS recvs, count(DISTINCT seq) FILTER (WHERE v < 6) AS lo,
           count(DISTINCT seq) FILTER (WHERE v >= 12) AS hi
    FROM strata GROUP BY GROUPING SETS ((bank, receiver, axis, lane, tap), (bank, axis, lane, tap))

    ), aux AS (SELECT axis, count(*) AS total FROM events GROUP BY axis)
    SELECT g.*, x.total FROM grouped g FULL JOIN aux x ON g.axis = x.axis
    $query$;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE reference AS ' || format(q, 'NOT') INTO plan;
    IF jsonb_path_exists(plan, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift")') THEN
        RAISE EXCEPTION 'Unexpected accelerated reference';
    END IF;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    FOREACH variant IN ARRAY ARRAY['inline', 'shared'] LOOP
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE actual AS ' ||
            format(q, CASE WHEN variant = 'inline' THEN 'NOT' ELSE '' END) INTO plan;
        INSERT INTO checks
        SELECT variant, (SELECT count(*) FROM actual),
               (SELECT count(*) FROM ((TABLE actual EXCEPT ALL TABLE reference)
                  UNION ALL (TABLE reference EXCEPT ALL TABLE actual)) delta),
               count(*) FILTER (WHERE node->>'Index Name' = 'bursts_pkey'),
               coalesce(sum((node->>'Actual Loops')::int) FILTER (WHERE node->>'Index Name' = 'bursts_pkey'), 0),
               coalesce(sum((node->>'Actual Loops')::int) FILTER (WHERE node->>'Relation Name' = 'dictionary'), 0),
               count(*) FILTER (WHERE node->>'Custom Plan Provider' LIKE 'Sift%'),
               (plan->0->'Plan'->>'Temp Written Blocks')::int
        FROM jsonb_path_query(plan, 'strict $.** ? (@."Actual Loops" > 0)') node;
        DROP TABLE actual;
    END LOOP;
END
$run$;
SELECT * FROM checks ORDER BY variant;
DO $$
BEGIN
    IF (SELECT count(*) FROM checks WHERE rows_out > 0 AND diff = 0 AND sift_nodes > 0 AND writes = 0) <> 2 THEN
        RAISE EXCEPTION 'Match native results for both reader strategies without temporary writes';
    END IF;
END
$$;
\if :{?strict}
DO $$
BEGIN
    IF EXISTS (SELECT FROM checks WHERE pk_plans > (SELECT pk_plans FROM checks WHERE variant = 'shared') OR dict_probes >
               (SELECT dict_probes FROM checks WHERE variant = 'shared')) THEN
        RAISE EXCEPTION 'Avoid repeating key lookups across equivalent readers';
    END IF;
END
$$;
\endif

DROP TABLE reference, checks, bursts, dictionary, receivers, memberships;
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
RESET random_page_cost;
RESET timezone;
