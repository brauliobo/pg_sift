-- Sibling aggregate reader fusion under UNION ALL over lateral jsonb_each:
-- positive fusion (inline + materialized CTEs, disjoint + overlapping windows,
-- serial + stamp index orderings, real NULLs, mapped collisions, GROUPING(),
-- differing expansion multiplicities) and negative safety controls (volatility,
-- session-dependent float8::text output cast, raising cast under LIMIT 1,
-- MVCC visibility inside a transaction, and cross-statement freshness).
SET client_min_messages = error;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET client_min_messages = warning;
SET jit = off;
SET work_mem = '32MB';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;

CREATE TEMP TABLE rack(
    serial int PRIMARY KEY,
    bin int NOT NULL,
    cage int,
    tap int,
    slot int,
    grid int
);
INSERT INTO rack
SELECT i, i % 5, i % 3, i % 7, CASE WHEN i % 5 <> 0 THEN i % 9 END, i % 11
FROM generate_series(1, 2048) i;

CREATE TEMP TABLE feed(serial int PRIMARY KEY);
INSERT INTO feed SELECT i FROM generate_series(1, 2048, 8) i;

CREATE TEMP TABLE wires(board int, pin text, band text, PRIMARY KEY (board, pin));
INSERT INTO wires VALUES (0, 'a', 'm'), (0, 'b', 'm'), (1, 'a', 's');

CREATE TEMP TABLE pulses(seq int PRIMARY KEY, serial int, stamp date, board int, volts jsonb);
INSERT INTO pulses
SELECT i,
       1 + i / 8,
       DATE '2004-01-01' + ((i * 163) % 512),
       i % 3,
       jsonb_build_object('a', i % 17, 'b', (i * 97) % 19, 'c', i % 37, 'd', i % 11)
FROM generate_series(0, 16383) i;
VACUUM (FREEZE, ANALYZE) pulses, feed, rack, wires;

CREATE FUNCTION pg_temp.check_readers(ordering text, overlap bool)
RETURNS TABLE(ord text, ov bool, route text, providers int, shared_arms int, visits_ok bool, has_null bool, exact bool, no_spill bool)
LANGUAGE plpgsql AS $$
DECLARE
    head text := $q$
        WITH active AS MATERIALIZED (SELECT r.* FROM rack r WHERE serial IN (SELECT serial FROM feed)),
             points AS NOT MATERIALIZED (
                SELECT 1 AS win, p.seq, p.board, p.volts, r.bin, r.cage, r.tap, r.slot, r.grid
                FROM pulses p JOIN active r USING (serial)
                WHERE stamp BETWEEN '2004-01-01' AND '2004-01-21'
                UNION ALL
                SELECT 2 AS win, p.seq, p.board, p.volts, r.bin, r.cage, r.tap, r.slot, r.grid
                FROM pulses p JOIN active r USING (serial)
                WHERE stamp BETWEEN '2005-01-01' AND '2005-01-21'
             ), decoded AS NOT MATERIALIZED (
                SELECT win, seq, bin, cage, tap, slot, grid,
                       coalesce(w.band, j.key) AS band,
                       (j.value #>> '{}')::float8 AS v
                FROM points p CROSS JOIN LATERAL jsonb_each(p.volts) j
                LEFT JOIN wires w ON w.board = p.board AND w.pin = j.key
             )
    $q$;
    reducer text := 'count(DISTINCT seq) AS ticks, count(DISTINCT seq) FILTER (WHERE v >= 9) AS high, round(avg(v)::numeric, 6) AS volts';
    siblings text;
    sets_sql text := 'SELECT win, band, CASE WHEN GROUPING(bin)=0 THEN 1 WHEN GROUPING(cage)=0 THEN 2 '
        || 'WHEN GROUPING(tap)=0 THEN 3 WHEN GROUPING(slot)=0 THEN 4 WHEN GROUPING(grid)=0 THEN 5 END AS k, '
        || 'coalesce(bin, cage, tap, slot, grid) AS item, ' || reducer
        || ' FROM decoded GROUP BY win, band, GROUPING SETS ((bin),(cage),(tap),(slot),(grid))';
    id text;
    stmt text;
    plan jsonb;
    snaps int;
    reads int;
    sets_reads int;
    shared int;
    diff int;
    null_ok bool;
BEGIN
    IF overlap THEN
        head := replace(replace(head, '2005-01-01', '2004-01-10'), '2005-01-21', '2004-01-28');
    END IF;
    SELECT string_agg(format('SELECT win, band, %s AS k, %I AS item, %s FROM decoded GROUP BY 1, 2, 4', n, field, reducer),
                      ' UNION ALL ' ORDER BY n)
    INTO siblings
    FROM unnest(ARRAY['bin', 'cage', 'tap', 'slot', 'grid']) WITH ORDINALITY f(field, n);

    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || head || siblings;

    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL sift.enable_agg = on;

    FOREACH id IN ARRAY ARRAY['sets', 'inline', 'materialized'] LOOP
        stmt := CASE id
            WHEN 'sets' THEN head || sets_sql
            WHEN 'inline' THEN head || siblings
            ELSE replace(head, 'decoded AS NOT MATERIALIZED', 'decoded AS MATERIALIZED') || siblings
        END;
        EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, BUFFERS, TIMING OFF' ||
                CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
                ') CREATE TEMP TABLE got AS ' || stmt INTO plan;
        SELECT count(*),
               sum((node #>> '{Sift,Granules,Scanned}')::int),
               coalesce(max((node ->> 'Aggregates Sharing Scan')::int), 0)
        INTO snaps, reads, shared
        FROM jsonb_path_query(plan, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" > 0)') t(node);
        IF id = 'sets' THEN
            sets_reads := reads;
        END IF;
        SELECT count(*) INTO diff
        FROM ((TABLE got EXCEPT ALL TABLE wanted) UNION ALL (TABLE wanted EXCEPT ALL TABLE got)) d;
        SELECT EXISTS (SELECT FROM got WHERE k = 4 AND item IS NULL) INTO null_ok;
        DROP TABLE got;

        ord := ordering;
        ov := overlap;
        route := id;
        providers := snaps;
        shared_arms := shared;
        visits_ok := reads > 0 AND reads <= sets_reads;
        has_null := null_ok;
        exact := (diff = 0);
        no_spill := ((plan #>> '{0,Plan,Temp Written Blocks}') IS NOT DISTINCT FROM '0');
        RETURN NEXT;
    END LOOP;
    DROP TABLE wanted;
END $$;

-- 1. Positive: serial, stamp ordering (disjoint + overlapping)
CREATE INDEX pulse_col ON pulses USING sift_col (seq, serial, stamp, board, volts)
WITH (key_order = 'serial, stamp', paths = 'volts.* float8', preagg = 'off');

SELECT * FROM pg_temp.check_readers('serial', false)
UNION ALL
SELECT * FROM pg_temp.check_readers('serial', true)
ORDER BY ord, ov, route;

-- 2. Positive: stamp, serial ordering (disjoint + overlapping, zone-map pruned)
DROP INDEX pulse_col;
CREATE INDEX pulse_col ON pulses USING sift_col (seq, serial, stamp, board, volts)
WITH (key_order = 'stamp, serial', paths = 'volts.* float8', preagg = 'off');

SELECT * FROM pg_temp.check_readers('stamp', false)
UNION ALL
SELECT * FROM pg_temp.check_readers('stamp', true)
ORDER BY ord, ov, route;

-- Helper for parity + fused-arms inspection
CREATE FUNCTION pg_temp.check_query(label text, q text)
RETURNS TABLE(tag text, diff int, providers int, shared_arms int)
LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
BEGIN
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE _pg AS ' || q;

    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF' ||
            CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
            ') CREATE TEMP TABLE _sift AS ' || q INTO plan;

    tag := label;
    SELECT count(*) INTO diff
    FROM ((TABLE _sift EXCEPT ALL TABLE _pg) UNION ALL (TABLE _pg EXCEPT ALL TABLE _sift)) d;
    SELECT count(*), coalesce(max((node ->> 'Aggregates Sharing Scan')::int), 0)
    INTO providers, shared_arms
    FROM jsonb_path_query(plan, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" > 0)') t(node);
    DROP TABLE _pg, _sift;
    RETURN NEXT;
END $$;

-- 3. Positive: GROUPING() tags + real NULL vs grouping placeholder across fused sibling arms
SELECT * FROM pg_temp.check_query('grouping_tag', $q$
    WITH decoded AS NOT MATERIALIZED (
        SELECT p.seq, r.bin, r.slot, coalesce(w.band, j.key) AS band, (j.value #>> '{}')::float8 AS v
        FROM pulses p JOIN rack r USING (serial)
        CROSS JOIN LATERAL jsonb_each(p.volts) j
        LEFT JOIN wires w ON w.board = p.board AND w.pin = j.key
        WHERE p.stamp BETWEEN '2004-01-01' AND '2004-01-21'
    )
    SELECT 1 AS arm, band, GROUPING(slot) AS g_slot, slot AS item, count(DISTINCT seq) AS ticks, round(avg(v)::numeric, 6) AS av
    FROM decoded GROUP BY band, GROUPING SETS ((slot), ())
    UNION ALL
    SELECT 2 AS arm, band, GROUPING(bin) AS g_slot, bin AS item, count(DISTINCT seq) AS ticks, round(avg(v)::numeric, 6) AS av
    FROM decoded GROUP BY band, GROUPING SETS ((bin), ())
$q$);

-- 4. Positive: differing expansion multiplicities (CROSS JOIN vs LEFT JOIN LATERAL on empty JSON object)
INSERT INTO pulses VALUES (99999, 1, DATE '2004-01-05', 0, '{}'::jsonb);
REINDEX INDEX pulse_col;
VACUUM (FREEZE, ANALYZE) pulses;

SELECT * FROM pg_temp.check_query('diff_multiplicity', $q$
    SELECT 1 AS arm, r.bin AS item, count(DISTINCT p.seq) AS ticks, round(avg((j.value #>> '{}')::float8)::numeric, 6) AS av
    FROM pulses p JOIN rack r USING (serial)
    CROSS JOIN LATERAL jsonb_each(p.volts) j
    WHERE p.stamp BETWEEN '2004-01-01' AND '2004-01-21'
    GROUP BY r.bin
    UNION ALL
    SELECT 2 AS arm, r.bin AS item, count(DISTINCT p.seq) AS ticks, round(avg((j.value #>> '{}')::float8)::numeric, 6) AS av
    FROM pulses p JOIN rack r USING (serial)
    LEFT JOIN LATERAL jsonb_each(p.volts) j ON true
    WHERE p.stamp BETWEEN '2004-01-01' AND '2004-01-21'
    GROUP BY r.bin
$q$);

-- 5. Negative: volatile predicate prevents fusion while preserving exact parity
SELECT * FROM pg_temp.check_query('neg_volatile', $q$
    WITH decoded AS NOT MATERIALIZED (
        SELECT p.seq, r.bin, r.cage, j.key AS band, (j.value #>> '{}')::float8 AS v
        FROM pulses p JOIN rack r USING (serial)
        CROSS JOIN LATERAL jsonb_each(p.volts) j
        WHERE p.stamp BETWEEN '2004-01-01' AND '2004-01-21'
    )
    SELECT 1 AS arm, band, bin AS item, count(DISTINCT seq) AS ticks, round(avg(v)::numeric, 6) AS av
    FROM decoded WHERE random() >= 0 GROUP BY band, bin
    UNION ALL
    SELECT 2 AS arm, band, cage AS item, count(DISTINCT seq) AS ticks, round(avg(v)::numeric, 6) AS av
    FROM decoded GROUP BY band, cage
$q$);

-- 6. Negative: session-dependent float8::text output cast prevents fusion
SELECT * FROM pg_temp.check_query('neg_float8out', $q$
    WITH decoded AS NOT MATERIALIZED (
        SELECT p.seq, r.bin, r.cage, j.key AS band, (j.value #>> '{}')::float8 AS v
        FROM pulses p JOIN rack r USING (serial)
        CROSS JOIN LATERAL jsonb_each(p.volts) j
        WHERE p.stamp BETWEEN '2004-01-01' AND '2004-01-21'
    )
    SELECT 1 AS arm, band, bin AS item, count(DISTINCT seq) FILTER (WHERE v::text <> '') AS ticks
    FROM decoded GROUP BY band, bin
    UNION ALL
    SELECT 2 AS arm, band, cage AS item, count(DISTINCT seq) FILTER (WHERE v::text <> '') AS ticks
    FROM decoded GROUP BY band, cage
$q$);

-- 7. Negative: raising cast in later arm under LIMIT 1 must NOT raise prematurely
CREATE TEMP TABLE bad_pulses(seq int PRIMARY KEY, serial int, stamp date, volts jsonb);
INSERT INTO bad_pulses
SELECT i, 1 + i % 16, DATE '2004-01-01' + (i % 10),
       CASE WHEN i = 50 THEN jsonb_build_object('a', 'not_a_float')
            ELSE jsonb_build_object('a', (i % 11)::float8) END
FROM generate_series(1, 200) i;
CREATE INDEX bad_pulses_col ON bad_pulses USING sift_col (seq, serial, stamp, volts)
WITH (key_order = 'stamp, serial', paths = 'volts.* float8', preagg = 'off');
VACUUM (FREEZE, ANALYZE) bad_pulses;

SELECT arm, cnt > 0 AS got_row FROM (
    SELECT 1 AS arm, count(*) AS cnt
    FROM bad_pulses p CROSS JOIN LATERAL jsonb_each(p.volts) j
    WHERE p.stamp = DATE '2004-01-01'
    GROUP BY p.serial
    UNION ALL
    SELECT 2 AS arm, count(*) AS cnt
    FROM bad_pulses p CROSS JOIN LATERAL jsonb_each(p.volts) j
    WHERE p.stamp BETWEEN DATE '2004-01-01' AND DATE '2004-01-10'
      AND (j.value #>> '{}')::float8 >= 0
    GROUP BY p.serial
) s LIMIT 1;

-- 8. MVCC visibility inside a transaction + cross-statement freshness
BEGIN;
DELETE FROM pulses WHERE seq < 400;
UPDATE pulses SET volts = jsonb_build_object('a', 15, 'b', 15) WHERE seq BETWEEN 400 AND 420;
SELECT * FROM pg_temp.check_query('mvcc_tx', $q$
    WITH decoded AS NOT MATERIALIZED (
        SELECT p.seq, r.bin, r.cage, coalesce(w.band, j.key) AS band, (j.value #>> '{}')::float8 AS v
        FROM pulses p JOIN rack r USING (serial)
        CROSS JOIN LATERAL jsonb_each(p.volts) j
        LEFT JOIN wires w ON w.board = p.board AND w.pin = j.key
        WHERE p.stamp BETWEEN '2004-01-01' AND '2004-01-21'
    )
    SELECT 1 AS arm, band, bin AS item, count(DISTINCT seq) AS ticks, round(avg(v)::numeric, 6) AS av
    FROM decoded GROUP BY band, bin
    UNION ALL
    SELECT 2 AS arm, band, cage AS item, count(DISTINCT seq) AS ticks, round(avg(v)::numeric, 6) AS av
    FROM decoded GROUP BY band, cage
$q$);
ROLLBACK;

SELECT * FROM pg_temp.check_query('post_rollback', $q$
    WITH decoded AS NOT MATERIALIZED (
        SELECT p.seq, r.bin, r.cage, coalesce(w.band, j.key) AS band, (j.value #>> '{}')::float8 AS v
        FROM pulses p JOIN rack r USING (serial)
        CROSS JOIN LATERAL jsonb_each(p.volts) j
        LEFT JOIN wires w ON w.board = p.board AND w.pin = j.key
        WHERE p.stamp BETWEEN '2004-01-01' AND '2004-01-21'
    )
    SELECT 1 AS arm, band, bin AS item, count(DISTINCT seq) AS ticks, round(avg(v)::numeric, 6) AS av
    FROM decoded GROUP BY band, bin
    UNION ALL
    SELECT 2 AS arm, band, cage AS item, count(DISTINCT seq) AS ticks, round(avg(v)::numeric, 6) AS av
    FROM decoded GROUP BY band, cage
$q$);

DROP FUNCTION pg_temp.check_readers(text, bool);
DROP FUNCTION pg_temp.check_query(text, text);
DROP TABLE bad_pulses, pulses, feed, rack, wires;
RESET sift.async_maintenance;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET work_mem;
RESET jit;
