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
    bank text NOT NULL,
    port integer NOT NULL,
    chip integer NOT NULL,
    samples jsonb NOT NULL
);
CREATE TEMP TABLE channels (bus integer, pin text, label text NOT NULL, PRIMARY KEY(bus, pin));
INSERT INTO channels VALUES (0, 'x', 'in'), (1, 'x', 'out'), (0, 'y', 'out'), (1, 'y', 'in');
INSERT INTO packets
SELECT i, i % 8, date '2012-02-01' + (i / 8) % 59, (i / 472) % 2,
       ('b' || (i / 944) % 3), (i / 2832) % 4, (i / 11328) % 2,
       jsonb_build_object('x', i % 17, 'y', i % 19)
FROM generate_series(0, 16383) i;
VACUUM (FREEZE, ANALYZE) packets, channels;
CREATE INDEX packets_col ON packets USING sift_col (seq, rack, stamp, bus, bank, port, chip, samples)
WITH (key_order='rack, stamp', paths='samples.* float8', preagg='off', track_changes='seq');
CREATE INDEX packets_day ON packets USING sift_preagg (rack, stamp, bus)
WITH (base='packets_col', unnest='samples.*', measures='avg(value), count(value)', granularity='granule');

SELECT count(*) AS entries,
       count(DISTINCT (rack, stamp, bus, pin)) AS narrow,
       count(DISTINCT (rack, stamp, bus, pin, bank)) AS by_bank,
       count(DISTINCT (rack, stamp, bus, pin, port)) AS by_port,
       count(DISTINCT (rack, stamp, bus, pin, bank, port)) AS wide
FROM packets CROSS JOIN LATERAL jsonb_object_keys(samples) pin;

CREATE FUNCTION pg_temp.probe(layout text, attr text, aligned boolean)
RETURNS TABLE (idx text, stored integer, scanned integer, parity boolean, reason text)
LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        SELECT p.%I, c.label, count(*) AS n, avg((s.value #>> '{}')::float8) AS reading
        FROM packets p CROSS JOIN LATERAL jsonb_each(p.samples) s
        LEFT JOIN channels c ON c.bus = p.bus AND c.pin = s.key
        WHERE p.stamp >= %L::date AND p.stamp <= %L::date
        GROUP BY 1, 2
    $q$, attr, CASE WHEN aligned THEN '2012-02-01' ELSE '2012-02-11' END,
               CASE WHEN aligned THEN '2012-02-29' ELSE '2012-03-10' END);
    j jsonb;
    node jsonb;
    target text := CASE
        WHEN attr = 'rack' THEN 'packets_day'
        WHEN attr = 'chip' OR layout = 'narrow' THEN NULL
        WHEN layout IN ('wide', 'wide alone') THEN 'packets_wide'
        ELSE 'packets_' || attr END;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) ' || q INTO j;
    node := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    IF node IS NULL THEN RAISE EXCEPTION 'no aggregate plan'; END IF;
    idx := node->>'Derived Index';
    stored := coalesce((node #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0);
    scanned := coalesce((node #>> '{Sift,Granules,Scanned}')::int, 0);
    reason := node #>> '{Sift,Derived Coverage,Fallback Reason}';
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
    IF NOT parity OR stored + scanned = 0
       OR (idx IS NOT NULL AND idx IS DISTINCT FROM target)
       OR (target IS NULL AND (stored <> 0 OR scanned = 0))
       OR (target IS NOT NULL AND (stored = 0 OR scanned <> 0 OR idx IS NULL)
           AND NOT (attr = 'port' AND layout IN ('wide', 'split'))
           AND reason IS DISTINCT FROM 'cube_cost_exceeds_raw') THEN
        RAISE EXCEPTION '% % aligned %, expected %, got %, stored %, scanned %, parity %',
            layout, attr, aligned, target, idx, stored, scanned, parity;
    END IF;
    DROP TABLE accelerated, reference;
    RETURN NEXT;
END $$;

CREATE FUNCTION pg_temp.matrix(layout text)
RETURNS TABLE (design text, attr text, aligned boolean, idx text, stored integer, scanned integer, parity boolean,
               reason text)
LANGUAGE sql AS $$
    SELECT layout, dim, whole, p.*
    FROM (VALUES ('rack'), ('bank'), ('port'), ('chip')) d(dim)
    CROSS JOIN (VALUES (true), (false)) w(whole)
    CROSS JOIN LATERAL pg_temp.probe(layout, dim, whole) p
$$;
CREATE TEMP TABLE probes AS SELECT * FROM pg_temp.matrix('narrow');
\if :{?diagnostics}
SELECT pg_relation_size('packets_day') AS narrow_bytes;
\endif
CREATE INDEX packets_wide ON packets USING sift_preagg (rack, stamp, bus, bank, port)
WITH (base='packets_col', unnest='samples.*', measures='avg(value), count(value)', granularity='granule');
INSERT INTO probes SELECT * FROM pg_temp.matrix('wide');
\if :{?diagnostics}
SELECT pg_relation_size('packets_wide') AS wide_bytes;
\endif
BEGIN;
DROP INDEX packets_day;
SELECT 'wide alone', aligned, p.* FROM (VALUES (true), (false)) w(aligned)
CROSS JOIN LATERAL pg_temp.probe('wide alone', 'port', aligned) p ORDER BY 2;
ROLLBACK;
DROP INDEX packets_wide;
CREATE INDEX packets_bank ON packets USING sift_preagg (rack, stamp, bus, bank)
WITH (base='packets_col', unnest='samples.*', measures='avg(value), count(value)', granularity='granule');
CREATE INDEX packets_port ON packets USING sift_preagg (rack, stamp, bus, port)
WITH (base='packets_col', unnest='samples.*', measures='avg(value), count(value)', granularity='granule');
INSERT INTO probes SELECT * FROM pg_temp.matrix('split');
\if :{?diagnostics}
SELECT pg_relation_size('packets_bank') + pg_relation_size('packets_port') AS split_bytes;
\endif
SELECT design, attr, aligned, stored + scanned AS units, parity FROM probes ORDER BY 1, 2, 3;
\if :{?diagnostics}
TABLE probes ORDER BY 1, 2, 3;
\endif
SELECT bool_or(scanned > 0 OR idx IS NULL) AS gap FROM probes
WHERE attr='port' AND design IN ('wide', 'split') AND reason IS DISTINCT FROM 'cube_cost_exceeds_raw' \gset
DROP INDEX packets_day, packets_bank;
SELECT 'port alone', aligned, p.* FROM (VALUES (true), (false)) w(aligned)
CROSS JOIN LATERAL pg_temp.probe('port alone', 'port', aligned) p ORDER BY 2;
DROP TABLE probes;
DROP FUNCTION pg_temp.matrix(text), pg_temp.probe(text, text, boolean);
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
DO $$ BEGIN RAISE EXCEPTION 'overlapping cubes hide integer grouping keys'; END $$;
\endif
\endif
\endif
\unset gap
