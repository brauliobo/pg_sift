-- Combined LATERAL jsonb_each + GROUPING SETS over pulled-up CTE/UNION ALL
-- inputs (PlaceHolderVar unwrapping) and sound projection pruning on
-- materialized dimension CTEs, with positive and negative safety controls.
SET client_min_messages = error;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '16MB';
SET maintenance_work_mem = '96MB';

CREATE TEMP TABLE devices (
    port int PRIMARY KEY,
    rack int,
    pin int,
    code int,
    notes text,
    meta jsonb
);
INSERT INTO devices
SELECT i, nullif(i % 8, 0), nullif(i % 11, 0), i % 5,
       repeat(md5(i::text), 32),
       jsonb_build_object('pad', repeat('x', 256), 'id', i)
FROM generate_series(0, 1023) i;

CREATE TEMP TABLE codes (code int);
INSERT INTO codes VALUES (0), (1), (1), (2), (NULL);

CREATE TEMP TABLE pulses (
    seq int PRIMARY KEY,
    port int,
    stamp date,
    volt jsonb,
    tags text[]
);
INSERT INTO pulses
SELECT i, i % 1024, DATE '2012-02-01' + (i / 1024) % 4 + 366 * ((i / 4096) % 2),
       jsonb_build_object('x', i % 11, 'y', i % 17),
       ARRAY['t' || (i % 3), 't' || ((i + 1) % 3)]
FROM generate_series(0, 16383) i;
VACUUM (FREEZE, ANALYZE) pulses, devices, codes;

CREATE INDEX pulses_col ON pulses USING sift_col (seq, port, stamp, volt, tags)
WITH (key_order = 'stamp,port', paths = 'volt.* float8, tags[] text', preagg = 'off');

CREATE FUNCTION pg_temp.check_query(
    label text,
    q text,
    expect_sift bool,
    max_storage_kb int DEFAULT NULL
) RETURNS TABLE (
    case_name text,
    parity bool,
    rows_out bigint,
    sift_passes int,
    seq_scans int,
    storage_ok bool
) LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    p jsonb;
    diff bigint;
    st int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE ref_out AS ' || q INTO j;
    IF jsonb_path_exists(j, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name" == "pulses_col")') THEN
        RAISE EXCEPTION 'reference plan accelerated for %', label;
    END IF;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE got_out AS ' || q INTO j;
    p := j #> '{0,Plan}';

    SELECT count(*) INTO diff
    FROM ((TABLE ref_out EXCEPT ALL TABLE got_out) UNION ALL (TABLE got_out EXCEPT ALL TABLE ref_out)) d;

    case_name := label;
    parity := (diff = 0);
    SELECT count(*) INTO rows_out FROM got_out;
    sift_passes := CASE WHEN p->>'Custom Plan Provider' = 'Sift Aggregate'
                        THEN (p->>'Actual Loops')::int ELSE 0 END;
    seq_scans := jsonb_array_length(jsonb_path_query_array(
        p, 'strict $.** ? (@."Relation Name" == "pulses" && @."Node Type" == "Seq Scan" && @."Actual Loops" > 0)'));
    st := (jsonb_path_query_first(p, 'strict $.**."Maximum Storage"') #>> '{}')::int;
    storage_ok := (max_storage_kb IS NULL)
        OR (current_setting('server_version_num')::int < 180000)
        OR (st IS NOT NULL AND st <= max_storage_kb);

    IF expect_sift AND (sift_passes <> 1 OR seq_scans <> 0) THEN
        RAISE EXCEPTION 'expected single Sift Aggregate pass for % (passes=%, seq_scans=%)',
            label, sift_passes, seq_scans;
    END IF;
    IF NOT parity THEN
        RAISE EXCEPTION 'parity mismatch for % (diff=%)', label, diff;
    END IF;
    IF NOT storage_ok THEN
        RAISE EXCEPTION 'materialized storage exceeded bound for % (got % kB, limit % kB)',
            label, st, max_storage_kb;
    END IF;

    DROP TABLE ref_out, got_out;
    RETURN NEXT;
END;
$$;

-- 1. Combined jsonb_each + GROUPING SETS (raw sift_col): wide & thin,
--    including wide-dimension projection pruning storage bound (<= 128 kB).
SELECT * FROM pg_temp.check_query('raw_wide', $q$
    WITH scope AS MATERIALIZED (
        SELECT devices.*, CASE WHEN code IN (SELECT code FROM codes) THEN code / 2 END zone
        FROM devices WHERE port < 1000
    ), events AS NOT MATERIALIZED (
        SELECT 1 slot, seq, port, rack, pin, zone, volt FROM pulses JOIN scope USING (port)
        WHERE stamp BETWEEN DATE '2012-02-01' AND DATE '2012-02-02'
        UNION ALL
        SELECT 2 slot, seq, port, rack, pin, zone, volt FROM pulses JOIN scope USING (port)
        WHERE stamp BETWEEN DATE '2013-02-01' AND DATE '2013-02-02'
    )
    SELECT slot, k, rack, pin, zone, GROUPING(rack, pin, zone) AS mask,
           avg(v::float8) av, count(DISTINCT seq) ticks,
           count(DISTINCT port) ports,
           count(DISTINCT seq) FILTER (WHERE v::float8 >= 8) hi
    FROM events CROSS JOIN LATERAL jsonb_each(volt) t(k, v)
    GROUP BY slot, k, GROUPING SETS (rack, pin, zone)
$q$, true, 128);

SELECT * FROM pg_temp.check_query('raw_thin', $q$
    WITH scope AS MATERIALIZED (
        SELECT port, rack, pin, CASE WHEN code IN (SELECT code FROM codes) THEN code / 2 END zone
        FROM devices WHERE port < 1000
    ), events AS NOT MATERIALIZED (
        SELECT 1 slot, seq, port, rack, pin, zone, volt FROM pulses JOIN scope USING (port)
        WHERE stamp BETWEEN DATE '2012-02-01' AND DATE '2012-02-02'
        UNION ALL
        SELECT 2 slot, seq, port, rack, pin, zone, volt FROM pulses JOIN scope USING (port)
        WHERE stamp BETWEEN DATE '2013-02-01' AND DATE '2013-02-02'
    )
    SELECT slot, k, rack, pin, zone, GROUPING(rack, pin, zone) AS mask,
           avg(v::float8) av, count(DISTINCT seq) ticks,
           count(DISTINCT port) ports,
           count(DISTINCT seq) FILTER (WHERE v::float8 >= 8) hi
    FROM events CROSS JOIN LATERAL jsonb_each(volt) t(k, v)
    GROUP BY slot, k, GROUPING SETS (rack, pin, zone)
$q$, true, 128);

-- Single-branch wide materialized CTE + jsonb_each + GROUPING SETS.
SELECT * FROM pg_temp.check_query('single_wide', $q$
    WITH scope AS MATERIALIZED (
        SELECT devices.*, CASE WHEN code IN (SELECT code FROM codes) THEN code / 2 END zone
        FROM devices WHERE port < 1000
    )
    SELECT k, rack, pin, zone, GROUPING(rack, pin, zone) AS mask,
           avg(v::float8) av, count(DISTINCT seq) ticks
    FROM pulses JOIN scope USING (port)
    CROSS JOIN LATERAL jsonb_each(volt) t(k, v)
    WHERE stamp BETWEEN DATE '2012-02-01' AND DATE '2012-02-02'
    GROUP BY k, GROUPING SETS (rack, pin, zone)
$q$, true, 128);

-- 2. Same combined forms with a daily sift_preagg index present.
CREATE INDEX daily ON pulses USING sift_preagg (port, stamp)
WITH (base = pulses_col, unnest = 'volt.*',
      measures = 'avg(value), count(distinct seq), count(distinct port), per_fact',
      granularity = granule);

SELECT * FROM pg_temp.check_query('daily_wide', $q$
    WITH scope AS MATERIALIZED (
        SELECT devices.*, CASE WHEN code IN (SELECT code FROM codes) THEN code / 2 END zone
        FROM devices WHERE port < 1000
    ), events AS NOT MATERIALIZED (
        SELECT 1 slot, seq, port, rack, pin, zone, volt FROM pulses JOIN scope USING (port)
        WHERE stamp BETWEEN DATE '2012-02-01' AND DATE '2012-02-02'
        UNION ALL
        SELECT 2 slot, seq, port, rack, pin, zone, volt FROM pulses JOIN scope USING (port)
        WHERE stamp BETWEEN DATE '2013-02-01' AND DATE '2013-02-02'
    )
    SELECT slot, k, rack, pin, zone, GROUPING(rack, pin, zone) AS mask,
           avg(v::float8) av, count(DISTINCT seq) ticks,
           count(DISTINCT port) ports,
           count(DISTINCT seq) FILTER (WHERE v::float8 >= 8) hi
    FROM events CROSS JOIN LATERAL jsonb_each(volt) t(k, v)
    GROUP BY slot, k, GROUPING SETS (rack, pin, zone)
$q$, true, 128);

SELECT * FROM pg_temp.check_query('daily_thin', $q$
    WITH scope AS MATERIALIZED (
        SELECT port, rack, pin, CASE WHEN code IN (SELECT code FROM codes) THEN code / 2 END zone
        FROM devices WHERE port < 1000
    ), events AS NOT MATERIALIZED (
        SELECT 1 slot, seq, port, rack, pin, zone, volt FROM pulses JOIN scope USING (port)
        WHERE stamp BETWEEN DATE '2012-02-01' AND DATE '2012-02-02'
        UNION ALL
        SELECT 2 slot, seq, port, rack, pin, zone, volt FROM pulses JOIN scope USING (port)
        WHERE stamp BETWEEN DATE '2013-02-01' AND DATE '2013-02-02'
    )
    SELECT slot, k, rack, pin, zone, GROUPING(rack, pin, zone) AS mask,
           avg(v::float8) av, count(DISTINCT seq) ticks,
           count(DISTINCT port) ports,
           count(DISTINCT seq) FILTER (WHERE v::float8 >= 8) hi
    FROM events CROSS JOIN LATERAL jsonb_each(volt) t(k, v)
    GROUP BY slot, k, GROUPING SETS (rack, pin, zone)
$q$, true, 128);

-- 3. Legitimate NULL vs rolled-up subtotal (GROUPING mask distinction).
SELECT * FROM pg_temp.check_query('null_vs_subtotal', $q$
    WITH scope AS MATERIALIZED (
        SELECT devices.*, CASE WHEN code IN (SELECT code FROM codes) THEN code / 2 END zone
        FROM devices WHERE port < 1000
    ), events AS NOT MATERIALIZED (
        SELECT 1 slot, seq, port, rack, pin, zone, volt FROM pulses JOIN scope USING (port)
        WHERE stamp BETWEEN DATE '2012-02-01' AND DATE '2012-02-02'
    )
    SELECT k, rack, pin, zone, GROUPING(rack, pin, zone) AS mask,
           count(*) n, count(DISTINCT seq) ticks
    FROM events CROSS JOIN LATERAL jsonb_each(volt) t(k, v)
    GROUP BY k, GROUPING SETS ((rack), (pin), (zone), ())
$q$, true, 128);

-- 4. Mapping collisions + weighted / DISTINCT semantics.
CREATE TEMP TABLE port_map (
    port int NOT NULL,
    lane int,
    weight float8 NOT NULL,
    notes text
);
INSERT INTO port_map
SELECT i % 1024, nullif((i % 7), 0), 1.0 + (i % 3) * 0.5, repeat(md5(i::text), 32)
FROM generate_series(0, 1535) i;
VACUUM (FREEZE, ANALYZE) port_map;

SELECT * FROM pg_temp.check_query('mapping_collisions_weighted', $q$
    WITH scope AS MATERIALIZED (
        SELECT port_map.* FROM port_map WHERE port < 500
    ), events AS NOT MATERIALIZED (
        SELECT seq, port, lane, weight, volt FROM pulses JOIN scope USING (port)
        WHERE stamp BETWEEN DATE '2012-02-01' AND DATE '2012-02-02'
    )
    SELECT k, lane, GROUPING(lane) AS mask,
           sum(v::float8 * weight) wsum,
           count(DISTINCT seq) ticks,
           count(DISTINCT port) ports
    FROM events CROSS JOIN LATERAL jsonb_each(volt) t(k, v)
    GROUP BY k, GROUPING SETS ((lane), ())
$q$, true, 256);

-- 5. Negative safety control: volatile unread column must NOT be pruned.
CREATE TEMP SEQUENCE vol_seq;
WITH scope AS MATERIALIZED (
    SELECT port, rack, pin, nextval('pg_temp.vol_seq') AS unused_vol
    FROM devices WHERE port < 10
), events AS NOT MATERIALIZED (
    SELECT seq, port, rack, pin, volt FROM pulses JOIN scope USING (port)
    WHERE stamp BETWEEN DATE '2012-02-01' AND DATE '2012-02-02'
)
SELECT count(*) AS groups_n
FROM (
    SELECT k, rack, pin, GROUPING(rack, pin), avg(v::float8)
    FROM events CROSS JOIN LATERAL jsonb_each(volt) t(k, v)
    GROUP BY k, GROUPING SETS (rack, pin)
) s;
SELECT last_value AS volatile_evals FROM pg_temp.vol_seq;

-- 6. Negative safety control: raising unread column must STILL raise.
DO $$
BEGIN
    PERFORM 1 FROM (
        WITH scope AS MATERIALIZED (
            SELECT port, rack, pin, 1 / (port - 5) AS unused_boom
            FROM devices WHERE port < 10
        ), events AS NOT MATERIALIZED (
            SELECT seq, port, rack, pin, volt FROM pulses JOIN scope USING (port)
            WHERE stamp BETWEEN DATE '2012-02-01' AND DATE '2012-02-02'
        )
        SELECT k, rack, pin, GROUPING(rack, pin), avg(v::float8)
        FROM events CROSS JOIN LATERAL jsonb_each(volt) t(k, v)
        GROUP BY k, GROUPING SETS (rack, pin)
    ) s;
    RAISE EXCEPTION 'expected division_by_zero';
EXCEPTION WHEN division_by_zero THEN
    RAISE NOTICE 'raising unread column preserved';
END;
$$;

-- 7. Negative safety control: multiple readers where reader 2 reads notes.
SELECT * FROM pg_temp.check_query('multi_reader_keeps_notes', $q$
    WITH scope AS MATERIALIZED (
        SELECT devices.* FROM devices WHERE port < 100
    ), r1 AS (
        SELECT k, rack, pin, GROUPING(rack, pin) AS mask, count(DISTINCT seq) ticks
        FROM pulses JOIN scope USING (port)
        CROSS JOIN LATERAL jsonb_each(volt) t(k, v)
        WHERE stamp BETWEEN DATE '2012-02-01' AND DATE '2012-02-02'
        GROUP BY k, GROUPING SETS (rack, pin)
    ), r2 AS (
        SELECT sum(length(notes)) AS total_len FROM scope
    )
    SELECT r1.k, r1.rack, r1.pin, r1.mask, r1.ticks, r2.total_len
    FROM r1 CROSS JOIN r2
$q$, false, NULL);

-- 8. Negative safety control: whole-row reference on materialized CTE.
SELECT * FROM pg_temp.check_query('whole_row_ref_kept', $q$
    WITH scope AS MATERIALIZED (
        SELECT port, rack, notes FROM devices WHERE port < 20
    )
    SELECT count(*) AS n, sum(length((row_to_json(scope))::text)) AS jlen
    FROM scope
$q$, false, NULL);

-- 9. Negative safety control: independent list expansions stay isolated.
SELECT * FROM pg_temp.check_query('independent_list_expansions', $q$
    WITH scope AS MATERIALIZED (
        SELECT devices.* FROM devices WHERE port < 200
    )
    SELECT k, tag, rack, pin, GROUPING(rack, pin) AS mask,
           count(*) AS pairs, count(DISTINCT seq) AS ticks
    FROM pulses JOIN scope USING (port)
    CROSS JOIN LATERAL jsonb_each(volt) t(k, v)
    CROSS JOIN LATERAL unnest(tags) u(tag)
    WHERE stamp BETWEEN DATE '2012-02-01' AND DATE '2012-02-02'
    GROUP BY k, tag, GROUPING SETS (rack, pin)
$q$, false, NULL);

-- 10. Negative safety control: empty dimension and empty fact inputs.
SELECT * FROM pg_temp.check_query('empty_dim', $q$
    WITH scope AS MATERIALIZED (
        SELECT devices.*, CASE WHEN code IN (SELECT code FROM codes) THEN code / 2 END zone
        FROM devices WHERE port < 0
    ), events AS NOT MATERIALIZED (
        SELECT 1 slot, seq, port, rack, pin, zone, volt FROM pulses JOIN scope USING (port)
        WHERE stamp BETWEEN DATE '2012-02-01' AND DATE '2012-02-02'
        UNION ALL
        SELECT 2 slot, seq, port, rack, pin, zone, volt FROM pulses JOIN scope USING (port)
        WHERE stamp BETWEEN DATE '2013-02-01' AND DATE '2013-02-02'
    )
    SELECT slot, k, rack, pin, zone, GROUPING(rack, pin, zone) AS mask,
           avg(v::float8) av, count(DISTINCT seq) ticks
    FROM events CROSS JOIN LATERAL jsonb_each(volt) t(k, v)
    GROUP BY slot, k, GROUPING SETS (rack, pin, zone)
$q$, false, NULL);

SELECT * FROM pg_temp.check_query('empty_fact', $q$
    WITH scope AS MATERIALIZED (
        SELECT devices.*, CASE WHEN code IN (SELECT code FROM codes) THEN code / 2 END zone
        FROM devices WHERE port < 1000
    ), events AS NOT MATERIALIZED (
        SELECT 1 slot, seq, port, rack, pin, zone, volt FROM pulses JOIN scope USING (port)
        WHERE stamp < DATE '2000-01-01'
        UNION ALL
        SELECT 2 slot, seq, port, rack, pin, zone, volt FROM pulses JOIN scope USING (port)
        WHERE stamp < DATE '2000-01-01'
    )
    SELECT slot, k, rack, pin, zone, GROUPING(rack, pin, zone) AS mask,
           avg(v::float8) av, count(DISTINCT seq) ticks
    FROM events CROSS JOIN LATERAL jsonb_each(volt) t(k, v)
    GROUP BY slot, k, GROUPING SETS (rack, pin, zone)
$q$, false, NULL);

-- 11. Negative safety control: RLS policy must not be bypassed.
CREATE TABLE rls_devices (
    port int PRIMARY KEY,
    rack int,
    pin int,
    notes text
);
INSERT INTO rls_devices SELECT port, rack, pin, notes FROM devices WHERE port < 64;
ALTER TABLE rls_devices ENABLE ROW LEVEL SECURITY;
ALTER TABLE rls_devices FORCE ROW LEVEL SECURITY;
CREATE POLICY rls_devices_even ON rls_devices FOR SELECT USING (port % 2 = 0);

CREATE TABLE rls_pulses (
    seq int PRIMARY KEY,
    port int,
    stamp date,
    volt jsonb
);
INSERT INTO rls_pulses SELECT seq, port, stamp, volt FROM pulses WHERE port < 64 AND seq < 4096;
CREATE INDEX rls_pulses_col ON rls_pulses USING sift_col (seq, port, stamp, volt)
WITH (key_order = 'stamp,port', paths = 'volt.* float8', preagg = 'off');
VACUUM (FREEZE, ANALYZE) rls_devices, rls_pulses;

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'sift_rls_probe') THEN
        CREATE ROLE sift_rls_probe NOSUPERUSER;
    END IF;
END;
$$;
GRANT SELECT ON rls_devices, rls_pulses TO sift_rls_probe;

SET ROLE sift_rls_probe;
SELECT * FROM pg_temp.check_query('rls_dim_guarded', $q$
    WITH scope AS MATERIALIZED (
        SELECT rls_devices.* FROM rls_devices
    ), events AS NOT MATERIALIZED (
        SELECT seq, port, rack, pin, volt FROM rls_pulses JOIN scope USING (port)
        WHERE stamp BETWEEN DATE '2012-02-01' AND DATE '2012-02-02'
    )
    SELECT k, rack, pin, GROUPING(rack, pin) AS mask, count(DISTINCT seq) ticks
    FROM events CROSS JOIN LATERAL jsonb_each(volt) t(k, v)
    GROUP BY k, GROUPING SETS (rack, pin)
$q$, false, NULL);
RESET ROLE;

DROP TABLE rls_pulses, rls_devices;
DROP ROLE sift_rls_probe;
DROP SEQUENCE pg_temp.vol_seq;
DROP FUNCTION pg_temp.check_query(text, text, bool, int);
DROP TABLE port_map, pulses, codes, devices;
RESET maintenance_work_mem;
RESET work_mem;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET jit;
RESET client_min_messages;
