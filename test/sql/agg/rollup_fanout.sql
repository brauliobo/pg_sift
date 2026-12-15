SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname='pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET max_parallel_workers_per_gather = 0;

CREATE TEMP TABLE circuit (
    pin   int PRIMARY KEY,
    coil  text,
    racks text[],
    buses text[]
);
INSERT INTO circuit VALUES
    (1, 'round', ARRAY['a','a','b'], ARRAY['x','y']),
    (2, NULL, NULL, ARRAY[]::text[]),
    (3, 'round', ARRAY['c',NULL], ARRAY['x','x','z']),
    (4, 'flat', ARRAY[]::text[], NULL),
    (5, 'flat', ARRAY['sealed'], ARRAY['sealed']);

CREATE TEMP TABLE permit (pin int PRIMARY KEY);
INSERT INTO permit VALUES (1), (2), (3), (4);

CREATE TEMP TABLE wiring (
    bank int,
    port text,
    lane text,
    PRIMARY KEY (bank, port)
);
INSERT INTO wiring VALUES (0,'i','ac'), (0,'q','ac'), (1,'q','dc');

CREATE TEMP TABLE pulse (
    seq   int PRIMARY KEY,
    pin   int NOT NULL,
    stamp date NOT NULL,
    bank  int NOT NULL,
    volts jsonb NOT NULL
);
INSERT INTO pulse
SELECT i, 1 + i % 5, DATE '2032-03-19' + i % 41 + 364 * ((i / 41) % 2), i % 2,
       jsonb_build_object('i', i % 32, 'q', 31 - i % 32, 'z', CASE WHEN i % 3 <> 0 THEN i % 16 END)
FROM generate_series(1, 4096) AS t(i);

CREATE INDEX pulse_col ON pulse USING sift_col (seq, pin, stamp, bank, volts)
    WITH (key_order = 'pin, stamp', paths = 'volts.* float8', preagg = 'off');
CREATE INDEX pulse_day ON pulse USING sift_preagg (pin, stamp, bank)
    WITH (base = 'pulse_col', unnest = 'volts.*', granularity = 'granule',
          measures = 'avg(value), count(distinct seq), buckets(value, 9, 23), per_fact');
ANALYZE pulse;
ANALYZE circuit;
ANALYZE wiring;
ANALYZE permit;

CREATE TEMP VIEW wave AS
WITH bands AS (
    SELECT seq, pin, bank, volts, 0 AS cycle, stamp AS tick
    FROM pulse
    WHERE stamp BETWEEN DATE '2032-03-23' AND DATE '2032-04-21'
      AND pin IN (SELECT pin FROM permit)
    UNION ALL
    SELECT seq, pin, bank, volts, 1 AS cycle, stamp - 364 AS tick
    FROM pulse
    WHERE stamp BETWEEN DATE '2033-03-22' AND DATE '2033-04-20'
      AND pin IN (SELECT pin FROM permit)
)
SELECT seq, pin, cycle, tick, coalesce(w.lane, e.key) AS lane, (e.value #>> '{}')::float8 AS v
FROM bands b
CROSS JOIN LATERAL jsonb_each(b.volts) e
LEFT JOIN wiring w ON w.bank = b.bank AND w.port = e.key;

CREATE TEMP VIEW native AS
SELECT axis, label, cycle, tick, lane, avg(v) AS mean, count(DISTINCT pin) AS pins,
       count(DISTINCT seq) AS pulses,
       count(DISTINCT seq) FILTER (WHERE v < 9) AS low,
       count(DISTINCT seq) FILTER (WHERE v >= 9 AND v < 23) AS mid,
       count(DISTINCT seq) FILTER (WHERE v >= 23) AS high
FROM (
    SELECT 'rack' AS axis, r.label, w.* FROM wave w JOIN circuit c USING (pin)
    LEFT JOIN LATERAL unnest(c.racks) r(label) ON true
    UNION ALL
    SELECT 'bus', b.label, w.* FROM wave w JOIN circuit c USING (pin)
    LEFT JOIN LATERAL unnest(c.buses) b(label) ON true
    UNION ALL
    SELECT 'coil', c.coil, w.* FROM wave w JOIN circuit c USING (pin)
    UNION ALL
    SELECT 'net', NULL, w.* FROM wave w
) AS unfolded
GROUP BY axis, label, cycle, tick, lane;

CREATE FUNCTION pg_temp.verify(raw boolean, populated boolean) RETURNS boolean LANGUAGE plpgsql AS $fn$
DECLARE
    stmt text := $query$
WITH bands AS (
    SELECT seq, pin, bank, volts, 0 AS cycle, stamp AS tick
    FROM pulse
    WHERE stamp BETWEEN DATE '2032-03-23' AND DATE '2032-04-21'
      AND pin IN (SELECT pin FROM permit)
    UNION ALL
    SELECT seq, pin, bank, volts, 1 AS cycle, stamp AS tick
    FROM pulse
    WHERE stamp BETWEEN DATE '2033-03-22' AND DATE '2033-04-20'
      AND pin IN (SELECT pin FROM permit)
),
wave AS (
    SELECT seq, pin, cycle, tick, coalesce(w.lane, e.key) AS lane, (e.value #>> '{}')::float8 AS v
    FROM bands b
    CROSS JOIN LATERAL jsonb_each(b.volts) e
    LEFT JOIN wiring w ON w.bank = b.bank AND w.port = e.key
),
states AS MATERIALIZED (
    SELECT pin, cycle, tick, lane,
           sum(v) AS volts, count(v) AS samples, count(DISTINCT seq) AS pulses,
           count(DISTINCT seq) FILTER (WHERE v < 9) AS low,
           count(DISTINCT seq) FILTER (WHERE v >= 9 AND v < 23) AS mid,
           count(DISTINCT seq) FILTER (WHERE v >= 23) AS high
    FROM wave
    GROUP BY pin, cycle, tick, lane
),
links AS (
    SELECT c.pin, l.axis, l.label, count(*) AS copies
    FROM circuit c
    CROSS JOIN LATERAL (
        SELECT 'rack' AS axis, r.label FROM (VALUES (1)) seed LEFT JOIN LATERAL unnest(c.racks) r(label) ON true
        UNION ALL
        SELECT 'bus', b.label FROM (VALUES (1)) seed LEFT JOIN LATERAL unnest(c.buses) b(label) ON true
        UNION ALL
        SELECT 'coil', c.coil
        UNION ALL
        SELECT 'net', NULL
    ) l
    GROUP BY c.pin, l.axis, l.label
)
SELECT axis, label, cycle, tick - 364 * cycle AS tick, lane,
       sum(volts * copies) / nullif(sum(samples * copies), 0)::float8 AS mean,
       count(DISTINCT pin) AS pins, sum(pulses) AS pulses,
       sum(low) AS low, sum(mid) AS mid, sum(high) AS high
FROM states JOIN links USING (pin)
GROUP BY axis, label, cycle, tick, lane
$query$;
    plan jsonb;
    work jsonb;
    passes int;
    diff int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL sift.enable_scan = off;
    CREATE TEMP TABLE expected AS TABLE native;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL sift.enable_scan = on;
    PERFORM set_config('sift.agg_exact_float', raw::text, true);
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF) CREATE TEMP TABLE observed AS ' || stmt INTO plan;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL sift.enable_scan = off;
    SELECT count(*) INTO diff
    FROM ((TABLE expected EXCEPT ALL TABLE observed)
          UNION ALL (TABLE observed EXCEPT ALL TABLE expected)) AS delta;
    IF diff <> 0 OR EXISTS (TABLE observed) IS DISTINCT FROM populated THEN
        RAISE EXCEPTION 'unexpected output, difference %', diff;
    END IF;
    IF populated AND (EXISTS (SELECT FROM observed WHERE label = 'sealed')
                     OR (SELECT count(DISTINCT axis) FROM observed) <> 4
                     OR (SELECT count(DISTINCT cycle) FROM observed) <> 2) THEN
        RAISE EXCEPTION 'unexpected permissions or missing output';
    END IF;
    IF populated THEN
        SELECT count(*), jsonb_agg(n)->0 INTO passes, work
        FROM jsonb_path_query(plan, 'strict $.** ? (@."Index" == "pulse_col" || @."Relation Name" == "pulse")') n
        WHERE (n->>'Actual Loops')::int > 0;
        IF passes <> 1 OR work->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Aggregate'
                       OR (work->>'Actual Loops')::int IS DISTINCT FROM 1 THEN
            RAISE EXCEPTION 'expected one shared aggregate, saw %', passes;
        END IF;
        IF NOT raw AND work->>'Derived Index' IS DISTINCT FROM 'pulse_day' THEN
            RAISE EXCEPTION 'expected the daily cube';
        END IF;
        work := work #> '{Sift,Granules}';
        IF ((work->>'Scanned')::int > 0) IS DISTINCT FROM raw
           OR ((work->>'Answered From Stored Aggregates')::int > 0) IS DISTINCT FROM NOT raw THEN
            RAISE EXCEPTION 'unexpected granule work %', work;
        END IF;
    END IF;
    DROP TABLE observed, expected;
    RETURN true;
END $fn$;

SELECT pg_temp.verify(false, true) AS stored;
SELECT pg_temp.verify(true, true) AS scanned;
DELETE FROM permit WHERE pin <> 3;
SELECT pg_temp.verify(false, true) AS sparse;
DELETE FROM permit;
SELECT pg_temp.verify(false, false) AS empty;
DROP FUNCTION pg_temp.verify(boolean, boolean);
DROP VIEW native, wave;
DROP TABLE pulse, wiring, permit, circuit;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET max_parallel_workers_per_gather;
RESET client_min_messages;

