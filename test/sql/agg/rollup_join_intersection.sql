SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET work_mem = '32MB';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.async_maintenance = off;

CREATE TEMP TABLE pulses(seq int PRIMARY KEY, port int, amp int, volts jsonb);
CREATE TEMP TABLE taps(port int);
CREATE TEMP TABLE buses(port int);
CREATE TEMP TABLE hubs(port int);
INSERT INTO pulses
SELECT i, CASE WHEN i <> 32767 THEN i % 4096 END, i % 37,
       jsonb_build_object('a', i % 17, 'b', i % 13, 'c', i % 7)
FROM generate_series(0, 32767) i;
INSERT INTO taps SELECT i FROM generate_series(0, 4095, 8) i;
INSERT INTO taps VALUES (0), (8), (NULL);
INSERT INTO buses SELECT i FROM generate_series(1, 4095, 8) i;
INSERT INTO buses VALUES (1), (NULL);
INSERT INTO hubs TABLE buses;
INSERT INTO hubs VALUES (0), (0), (8);
CREATE INDEX pulse_col ON pulses USING sift_col(seq, port, amp, volts)
WITH (key_order = 'port', paths = 'volts.* float8', preagg = 'off');
VACUUM (FREEZE, ANALYZE) pulses, taps, buses, hubs;

CREATE TEMP TABLE work (
    label text, scanned int, probes bigint, spill bigint, providers int,
    result_rows bigint, hits bigint, unique_hits bigint, missing bigint, matches boolean
);
CREATE FUNCTION pg_temp.measure(label text, joins text, predicate text, shape text DEFAULT 'map')
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    q text;
    j jsonb;
    node jsonb;
    n int;
BEGIN
    q := format('SELECT %s count(*) AS hits, count(DISTINCT seq) AS unique_hits,
                      count(p.port) AS known, sum(%s) AS energy
                 FROM pulses p %s %s %s %s',
        CASE shape WHEN 'map' THEN 'k,' WHEN 'star' THEN 'amp,' ELSE '' END,
        CASE shape WHEN 'star' THEN 'amp' ELSE '(v#>>''{}'')::float8' END, joins,
        CASE WHEN shape <> 'star' THEN 'CROSS JOIN LATERAL jsonb_each(volts) j(k,v)' ELSE '' END,
        predicate, CASE WHEN shape <> 'scalar' THEN 'GROUP BY 1' ELSE '' END);
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE actual AS ' || q;
    EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, BUFFERS, FORMAT JSON, TIMING OFF) ' || q INTO j;
    SELECT count(*), jsonb_agg(x)->0 INTO n, node
    FROM jsonb_path_query(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")') x;
    INSERT INTO work SELECT label, (node#>>'{Sift,Granules,Scanned}')::int,
        (node#>>'{Sift,Unnest Work,Dimension Probes}')::bigint,
        (j#>>'{0,Plan,Temp Written Blocks}')::bigint, n, count(*), sum(hits), sum(unique_hits), sum(hits-known),
        NOT EXISTS ((TABLE wanted EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE wanted))
    FROM actual;
    DROP TABLE actual, wanted;
END $$;

DO $$
DECLARE
    dual_sets text := 'WHERE port IN (SELECT port FROM taps) AND port IN (SELECT port FROM buses)';
    linked text := 'JOIN taps t USING(port) JOIN buses b USING(port)';
BEGIN
    PERFORM pg_temp.measure('star', '', dual_sets, 'star');
    PERFORM pg_temp.measure('semi', '', dual_sets);
    PERFORM pg_temp.measure('exists', '', 'WHERE EXISTS (SELECT FROM taps t WHERE t.port=p.port)
                                           AND EXISTS (SELECT FROM buses b WHERE b.port=p.port)');
    PERFORM pg_temp.measure('inner', linked, '');
    PERFORM pg_temp.measure('scalar', linked, '', 'scalar');
    PERFORM pg_temp.measure('wide', '', 'WHERE port IN (SELECT port FROM taps)
                                         AND port IN (SELECT port::bigint FROM buses)');
    PERFORM pg_temp.measure('mixed', '', 'WHERE port IN (SELECT port FROM taps) AND port IN (1,3,5,NULL)');
    PERFORM pg_temp.measure('bounds', '', 'WHERE port IN (SELECT port FROM taps) AND port BETWEEN 1 AND 7');
    PERFORM pg_temp.measure('literal', '', format('WHERE port IN (%s) AND port IN (%s)',
        (SELECT string_agg(i::text, ',') FROM generate_series(0, 4095, 32) i),
        (SELECT string_agg(i::text, ',') FROM generate_series(1, 4095, 32) i)));
    PERFORM pg_temp.measure('sparse', '', 'WHERE port IN (SELECT port FROM taps) AND port IN (SELECT port FROM hubs)');
    PERFORM pg_temp.measure('fanout', 'JOIN taps t USING(port) JOIN hubs h USING(port)', '');
    PERFORM pg_temp.measure('anti', '', 'WHERE port IN (SELECT port FROM taps)
                                         AND NOT EXISTS (SELECT FROM buses b WHERE b.port=p.port)');
    PERFORM pg_temp.measure('left', 'LEFT JOIN taps t USING(port) LEFT JOIN buses b USING(port)', '');
END $$;

DO $$
DECLARE
    failures text;
BEGIN
    IF (SELECT count(*) FROM work) <> 13 OR EXISTS (SELECT FROM work WHERE NOT matches OR providers <> 1
        OR spill IS DISTINCT FROM 0 OR (label IN ('sparse', 'fanout', 'anti', 'left') AND coalesce(scanned, 0) <= 0)
        OR (label IN ('sparse', 'fanout', 'anti') AND coalesce(probes, 0) <= 0) OR CASE label
            WHEN 'scalar' THEN result_rows <> 1 OR hits <> 0 OR unique_hits <> 0
            WHEN 'sparse' THEN result_rows <> 3 OR hits <> 48 OR unique_hits <> 48 OR scanned > 2
            WHEN 'fanout' THEN result_rows <> 3 OR hits <> 144 OR unique_hits <> 48 OR scanned > 2
            WHEN 'anti' THEN result_rows <> 3 OR hits <> 12288 OR unique_hits <> 12288
            WHEN 'left' THEN result_rows <> 3 OR hits <> 98376 OR unique_hits <> 98304 OR missing <> 3
            WHEN 'star' THEN result_rows <> 0 OR scanned <> 0
            ELSE result_rows <> 0 END) THEN
        RAISE EXCEPTION 'Check native parity, aggregate choice, multiplicity, NULL preservation and sparse work';
    END IF;
    SELECT string_agg(label, ', ' ORDER BY label) INTO failures FROM work
    WHERE label NOT IN ('left', 'anti', 'sparse', 'fanout') AND (coalesce(scanned, 0) <> 0 OR coalesce(probes, 0) <> 0);
    IF failures IS NOT NULL THEN
        RAISE EXCEPTION 'Proven empty intersections must skip fact reads and probes for %', failures;
    END IF;
END $$;

SELECT count(*) AS cases, bool_and(matches) AS parity FROM work;

DROP FUNCTION pg_temp.measure(text, text, text, text);
DROP TABLE work, pulses, taps, buses, hubs;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET sift.async_maintenance;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET work_mem;
RESET client_min_messages;
