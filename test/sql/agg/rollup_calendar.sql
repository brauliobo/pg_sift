SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname='pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET jit = off;

CREATE TEMP TABLE packets (
    seq integer PRIMARY KEY,
    rack integer NOT NULL,
    stamp date NOT NULL,
    bus integer NOT NULL,
    samples jsonb NOT NULL
);
CREATE TEMP TABLE channels (bus integer, pin text, label text NOT NULL, PRIMARY KEY(bus, pin));
INSERT INTO channels VALUES (0, 'x', 'in'), (1, 'x', 'out'), (0, 'y', 'out'), (1, 'y', 'in');
INSERT INTO packets
SELECT i, i % 8, make_date(2011 + (i / 8) % 3, 2, 1) + (i / 24) % 59, (i / 1416) % 2,
       jsonb_build_object('x', i % 17, 'y', i % 19)
FROM generate_series(0, 24575) i;
VACUUM (FREEZE, ANALYZE) packets, channels;
CREATE INDEX packets_col ON packets USING sift_col (seq, rack, stamp, bus, samples)
WITH (key_order='rack, stamp', paths='samples.* float8', preagg='off', track_changes='seq');
CREATE INDEX packets_month ON packets USING sift_preagg (rack, date_trunc('month', stamp::timestamp), bus)
WITH (base='packets_col', unnest='samples.*', measures='avg(value), count(value)', refresh='manual', granularity='granule');

CREATE FUNCTION pg_temp.probe(stage text, y integer, aligned boolean)
RETURNS TABLE (yr integer, whole boolean, idx text, stored integer, scanned integer, misses bigint, parity boolean)
LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        SELECT p.rack, c.label, count(*) AS n, avg((s.value #>> '{}')::float8) AS reading
        FROM packets p CROSS JOIN LATERAL jsonb_each(p.samples) s
        LEFT JOIN channels c ON c.bus = p.bus AND c.pin = s.key
        WHERE p.stamp >= %L::date AND p.stamp <= %L::date
        GROUP BY 1, 2
    $q$, make_date(y, 2, CASE WHEN aligned THEN 1 ELSE 11 END),
          make_date(y, 3, CASE WHEN aligned THEN 1 ELSE 11 END) - 1);
    j jsonb;
    node jsonb;
    prev bigint;
    target text := CASE WHEN aligned THEN 'packets_month' WHEN stage <> 'monthly only' THEN 'packets_day' END;
BEGIN
    yr := y;
    whole := aligned;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL enable_seqscan = off;
    SELECT coalesce(sum(units), 0) INTO prev FROM sift.col_rollup_misses() WHERE rel='packets_col'::regclass;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) ' || q INTO j;
    node := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    IF node IS NULL THEN RAISE EXCEPTION 'no aggregate plan'; END IF;
    idx := node->>'Derived Index';
    stored := coalesce((node #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0);
    scanned := coalesce((node #>> '{Sift,Granules,Scanned}')::int, 0);
    SELECT coalesce(sum(units), 0)-prev INTO misses FROM sift.col_rollup_misses() WHERE rel='packets_col'::regclass;
    EXECUTE 'CREATE TEMP TABLE accelerated AS ' || q;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL enable_seqscan = on;
    EXECUTE 'CREATE TEMP TABLE reference AS ' || q;
    SELECT NOT EXISTS (
        (TABLE accelerated EXCEPT ALL TABLE reference)
        UNION ALL
        (TABLE reference EXCEPT ALL TABLE accelerated)
    ) AND EXISTS (TABLE reference) INTO parity;
    IF NOT parity OR misses <> scanned OR stored + scanned = 0
       OR idx IS DISTINCT FROM target
       OR (target IS NULL AND stored <> 0)
       OR (target IS NOT NULL AND stored = 0)
       OR (stage = 'patched' AND scanned = 0)
       OR (target IS NOT NULL AND stage IN ('monthly only', 'overlap', 'settled') AND scanned <> 0) THEN
        RAISE EXCEPTION 'year %, aligned %, stored %, scanned %, misses %, parity %',
            yr, whole, stored, scanned, misses, parity;
    END IF;
    DROP TABLE accelerated, reference;
    RETURN NEXT;
END $$;

CREATE FUNCTION pg_temp.check_windows(stage text) RETURNS TABLE (
    phase text, full_month boolean, chosen text, yr integer,
    from_cube integer, from_raw integer, miss_units bigint, exact boolean
) LANGUAGE sql AS $$
    SELECT stage, t.whole, t.idx, t.yr, t.stored, t.scanned, t.misses, t.parity
    FROM generate_series(2011, 2013) AS years(y) CROSS JOIN (VALUES (false), (true)) b(aligned)
    CROSS JOIN LATERAL pg_temp.probe(stage, y, aligned) t
$$;
SELECT * FROM pg_temp.check_windows('monthly only') ORDER BY 2, 4;
CREATE INDEX packets_day ON packets USING sift_preagg (rack, stamp, bus)
WITH (base='packets_col', unnest='samples.*', measures='avg(value), count(value)', refresh='manual', granularity='granule');
SELECT * FROM pg_temp.check_windows('overlap') ORDER BY 2, 4;

CREATE FUNCTION pg_temp.refresh_cubes() RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    cube regclass;
BEGIN
    FOREACH cube IN ARRAY ARRAY['packets_month'::regclass, 'packets_day'::regclass] LOOP
        IF (SELECT busy FROM sift.maintain(cube)) IS DISTINCT FROM false THEN
            RAISE EXCEPTION 'failed to refresh %', cube;
        END IF;
    END LOOP;
END $$;
CREATE FUNCTION pg_temp.check_lag(pending boolean) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    n integer;
    dirty bigint;
BEGIN
    SELECT count(*), min(dirty_granules) INTO n, dirty
    FROM sift.status() WHERE relation IN ('packets_day'::regclass, 'packets_month'::regclass)
      AND (dirty_granules > 0) = pending;
    IF n <> 2 THEN RAISE EXCEPTION 'unexpected lag, expected pending %', pending; END IF;
    RETURN dirty;
END $$;
UPDATE packets SET bus = bus + 1 WHERE seq IN (361, 369, 377);
SELECT pg_temp.check_lag(true) AS dirty_before;
SELECT * FROM pg_temp.check_windows('patched') ORDER BY 2, 4;
SELECT pg_temp.refresh_cubes();
SELECT pg_temp.check_lag(false) AS dirty_after;
CREATE TEMP TABLE refreshed AS SELECT * FROM pg_temp.check_windows('refreshed');
SELECT phase, full_month, chosen, yr, from_cube + from_raw AS units, exact
FROM refreshed ORDER BY 2, 4;
\if :{?diagnostics}
TABLE refreshed ORDER BY 2, 4;
\endif
SELECT bool_or(from_raw > 0) AS gap FROM refreshed \gset
DROP TABLE refreshed;
\if :{?diagnostics}
SELECT reason, units FROM sift.col_rollup_misses() WHERE rel='packets_col'::regclass ORDER BY reason;
\endif

VACUUM (FREEZE, ANALYZE) packets;
SELECT pg_temp.refresh_cubes();
SELECT * FROM pg_temp.check_windows('settled') ORDER BY 2, 4;
DROP FUNCTION pg_temp.check_lag(boolean);
DROP FUNCTION pg_temp.probe(text, integer, boolean), pg_temp.check_windows(text), pg_temp.refresh_cubes();
DROP TABLE packets, channels;
RESET sift.async_maintenance;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET jit;
\if :{?strict}
\if :strict
\if :gap
DO $$ BEGIN RAISE EXCEPTION 'refreshed mapped cubes still read patched granules'; END $$;
\endif
\endif
\endif
\unset gap
