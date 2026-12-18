SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname='pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET jit = off;
SET work_mem = '32MB';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;

CREATE TEMP TABLE rack(serial integer PRIMARY KEY, bin integer NOT NULL);
INSERT INTO rack SELECT i, i % 5 FROM generate_series(1, 8192) i;
CREATE TEMP TABLE feed(serial integer NOT NULL PRIMARY KEY);
INSERT INTO feed SELECT i FROM generate_series(1, 8192, 16) i;
CREATE TEMP TABLE wires(board int, pin text, band text, PRIMARY KEY(board, pin));
INSERT INTO wires VALUES (0, 'a', 'm'), (0, 'b', 'm'), (1, 'a', 's');
CREATE TEMP TABLE pulses(seq int PRIMARY KEY, serial int, stamp date, board int, volts jsonb);
INSERT INTO pulses
SELECT i, 1 + i / 8, date '2004-01-01' + ((i * 163) % 512), i % 3,
       jsonb_build_object('a', i % 17, 'b', (i * 97) % 19, 'c', i % 37, 'd', i % 11)
FROM generate_series(0, 65535) i; -- 65536 rows span 8 default 8192-row granules so disjoint stamp intervals prove zone-map pruning skips the gap.
VACUUM (FREEZE, ANALYZE) pulses, feed, rack, wires;

CREATE TEMP TABLE metrics (
    ordering text,
    probe text,
    scanned int,
    pruned int,
    n int,
    ticks bigint,
    PRIMARY KEY(ordering, probe)
);

CREATE FUNCTION pg_temp.test_windows(ordering text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    a text := 'SELECT 1 AS win, p.seq, p.board, p.volts, r.bin FROM pulses p JOIN active r USING(serial)
               WHERE stamp BETWEEN DATE ''2004-01-01'' AND DATE ''2004-01-10''';
    b text := replace(replace(a, '1 AS win', '2 AS win'), '2004-', '2005-');
    template text := $q$
        WITH active AS MATERIALIZED (SELECT r.* FROM rack r WHERE serial IN (SELECT serial FROM feed)),
             points AS NOT MATERIALIZED (%s)
        SELECT win, bin, coalesce(w.band, j.key) AS band, count(DISTINCT seq) AS ticks,
               count(DISTINCT seq) FILTER (WHERE (j.value #>> '{}')::float8 >= 9) AS high,
               avg((j.value #>> '{}')::float8) AS volts
        FROM points p CROSS JOIN LATERAL jsonb_each(p.volts) j LEFT JOIN wires w ON w.board = p.board AND w.pin = j.key
        GROUP BY 1, 2, 3
    $q$;
    id text;
    stmt text;
    arms text;
    plan jsonb;
    node jsonb;
BEGIN
    FOREACH id IN ARRAY ARRAY['first', 'second', 'disjoint', 'overlap', 'miss', 'nomatch', 'pins', 'rows'] LOOP
        arms := CASE id
            WHEN 'first' THEN a
            WHEN 'second' THEN b
            WHEN 'overlap' THEN replace(a, '01-10', '01-14') || ' UNION ALL ' ||
                replace(replace(b, '2005-01-01', '2004-01-10'), '2005-01-10', '2004-01-22')
            WHEN 'miss' THEN replace(replace(a || ' UNION ALL ' || b, '01-01', '02-20'), '01-10', '02-20')
            WHEN 'nomatch' THEN replace(a, '2004-', '2003-') || ' UNION ALL ' || replace(b, '2005-', '2006-')
            ELSE a || ' UNION ALL ' || b END;
        stmt := format(template, arms);
        IF id IN ('pins', 'rows') THEN
            stmt := replace(replace(stmt, 'coalesce(w.band, j.key)', 'j.key'),
                            ' LEFT JOIN wires w ON w.board = p.board AND w.pin = j.key', '');
        END IF;
        IF id = 'rows' THEN
            stmt := replace(stmt, 'count(DISTINCT seq)', 'count(*)');
        END IF;
        SET LOCAL sift.enable_scan = off;
        SET LOCAL sift.enable_col_scan = off;
        SET LOCAL sift.enable_agg = off;
        EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE wanted AS ' || stmt INTO plan;
        IF jsonb_path_exists(plan, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift")') THEN
            RAISE EXCEPTION 'Need native reference';
        END IF;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
        SET LOCAL sift.enable_agg = on;
        EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, BUFFERS, TIMING OFF' ||
                CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
                ') CREATE TEMP TABLE got AS ' || stmt INTO plan;
        node := plan #> '{0,Plan}';
        IF node->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Aggregate'
            OR node->>'Temp Written Blocks' IS DISTINCT FROM '0'
            OR EXISTS ((TABLE got EXCEPT ALL TABLE wanted) UNION ALL (TABLE wanted EXCEPT ALL TABLE got)) THEN
            RAISE EXCEPTION 'Expected accelerated exact windows without spill on % %', ordering, id;
        END IF;
        INSERT INTO metrics
        SELECT ordering, id,
               (node #>> '{Sift,Granules,Scanned}')::int,
               (node #>> '{Sift,Granules,Pruned By Zone Map}')::int,
               count(*), coalesce(sum(ticks), 0)
        FROM got;
        DROP TABLE wanted, got;
    END LOOP;
END $$;

CREATE INDEX pulse_col ON pulses USING sift_col(seq, serial, stamp, board, volts)
WITH (key_order='serial, stamp', paths='volts.* float8', preagg='off');
SELECT pg_temp.test_windows('serial') AS done \gset
DROP INDEX pulse_col;

CREATE INDEX pulse_col ON pulses USING sift_col(seq, serial, stamp, board, volts)
WITH (key_order='stamp, serial', paths='volts.* float8', preagg='off');
SELECT pg_temp.test_windows('stamp') AS done \gset

SELECT ordering, probe, scanned, pruned, n, ticks FROM metrics ORDER BY 1, 2;

DO $$
BEGIN
    IF (SELECT count(*) FROM metrics) <> 16 OR EXISTS (
        SELECT FROM metrics WHERE scanned IS NULL OR pruned IS NULL OR
        (probe IN ('miss', 'nomatch')) <> (n = 0) OR
        (probe IN ('first', 'second') AND n <> 30) OR
        (probe = 'overlap' AND n <> 60)
    ) OR EXISTS (
        SELECT FROM metrics a JOIN metrics b USING(ordering)
        WHERE a.probe = 'pins' AND b.probe = 'rows' AND a.ticks <> b.ticks
    ) THEN
        RAISE EXCEPTION 'Check sparse matches, overlap and direct pin counts';
    END IF;
    IF (SELECT max(scanned) FROM metrics WHERE ordering = 'stamp' AND probe IN ('disjoint', 'miss', 'pins', 'rows')) >
       (SELECT sum(scanned) FROM metrics WHERE ordering = 'stamp' AND probe IN ('first', 'second')) THEN
        RAISE EXCEPTION 'Keep separate stamp intervals through map expansion and skip the gap';
    END IF;
    IF (SELECT scanned FROM metrics WHERE ordering = 'stamp' AND probe = 'nomatch') <> 0 THEN
        RAISE EXCEPTION 'Expected zero granules scanned on out-of-range disjoint control';
    END IF;
END $$;

DROP FUNCTION pg_temp.test_windows(text);
DROP TABLE metrics, pulses, feed, rack, wires;
RESET sift.async_maintenance;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET work_mem;
RESET jit;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
