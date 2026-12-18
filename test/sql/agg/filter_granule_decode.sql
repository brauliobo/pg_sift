-- Per-granule proven-TRUE aggregate FILTER (WHERE ...) evaluation and column decode elision.
-- Verifies that when zone + NULL-coverage + column-delta proofs establish a FILTER is TRUE for
-- every row in a granule, filter-only input columns are not decoded (dense, prefix, suffix match
-- bare live-measure projection bytes), while partial-granule, no-match, and post-UPDATE nullable
-- sentinel rows preserve exact results.
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif

CREATE TEMP TABLE pulses (
    seq int PRIMARY KEY,
    bank int NOT NULL,
    stamp date,
    channel int,
    volts int,
    error_no int
);

INSERT INTO pulses
SELECT i,
       CASE WHEN i >= 63488 THEN i % 10 ELSE (i * 7) % 13 END,
       DATE '2011-01-01' + (i / 1024),
       CASE WHEN i % 29 <> 0 THEN (i * 13) % 41 END,
       CASE WHEN (i * 7) % 13 <> 11 AND i % 23 <> 0 THEN (i * 5) % 101 END,
       CASE WHEN i % 19 <> 0 THEN i % 1001 END
FROM generate_series(0, 65535) i; -- 65536 rows span 8 default 8192-row granules so per-granule proven-TRUE FILTER decode elision exercises aligned prefix/suffix, partial, dense, empty, and nullable-UPDATE granules.

VACUUM (FREEZE, ANALYZE) pulses;

BEGIN;
SET LOCAL client_min_messages = warning;
SET LOCAL sift.async_maintenance = off;
SET LOCAL work_mem = '32MB';
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL max_parallel_maintenance_workers = 0;
SET LOCAL jit = off;

CREATE INDEX pulse_col ON pulses USING sift_col (seq, bank, stamp, channel, volts, error_no)
    WITH (key_order = 'stamp,seq', preagg = 'off');

CREATE INDEX pulse_sum ON pulses USING sift_preagg (bank, stamp) INCLUDE (volts, error_no)
    WITH (base = 'pulse_col', granularity = 'granule',
          measures = 'count(*), sum(volts), count(volts), min(volts), max(volts), sum(volts) FILTER (WHERE error_no > 995)');

CREATE TEMP TABLE probes (
    label text PRIMARY KEY,
    raw int NOT NULL,
    stored int NOT NULL,
    decoded bigint NOT NULL
);

DO $$
DECLARE
    t record;
    clause text;
    q text;
    p jsonb;
    a jsonb;
BEGIN
    FOR t IN SELECT * FROM (VALUES
        ('bare',     NULL),
        ('dense',    'stamp >= DATE ''2011-01-01'''),
        ('suffix',   'stamp >= DATE ''2011-02-26'''),
        ('prefix',   'stamp < DATE ''2011-01-09'''),
        ('partial',  'stamp >= DATE ''2011-03-05'''),
        ('none',     'stamp >= DATE ''2011-03-06'''),
        ('nullable', 'stamp >= DATE ''2011-01-01''')
    ) v(label, pred) ORDER BY label = 'nullable', label LOOP
        IF t.label = 'nullable' THEN
            UPDATE pulses SET stamp = NULL, error_no = 100000, channel = 500 WHERE seq = 7;
            IF NOT FOUND THEN
                RAISE EXCEPTION 'Missing nullable control';
            END IF;
        END IF;
        clause := CASE WHEN t.pred IS NULL THEN '' ELSE format(' FILTER (WHERE %s)', t.pred) END;
        q := format(
            'SELECT bank, sum(volts), count(*) n, sum(error_no)%1$s e, count(DISTINCT channel)%1$s k
             FROM pulses GROUP BY bank',
            clause
        );
        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_col_scan = off;
        SET LOCAL sift.enable_scan = off;
        EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE expected AS ' || q INTO p;
        IF jsonb_path_exists(p, 'strict $.** ? (@."Custom Plan Provider" != null || @."Index Name" == "pulse_col")') THEN
            RAISE EXCEPTION '%: accelerated reference', t.label;
        END IF;
        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_col_scan = on;
        SET LOCAL sift.enable_scan = on;
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' ||
                CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
                ') CREATE TEMP TABLE actual AS ' || q INTO p;
        IF EXISTS ((TABLE expected EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE expected))
           OR (SELECT count(*) FROM actual) <> 13
           OR (t.label = 'nullable' AND EXISTS (SELECT FROM actual WHERE k > 41))
           OR (t.label = 'partial' AND (SELECT count(*) FROM actual WHERE e IS NULL AND k = 0) <> 3)
           OR (t.label = 'none' AND EXISTS (SELECT FROM actual WHERE e IS NOT NULL OR k <> 0)) THEN
            RAISE EXCEPTION '%: result mismatch', t.label;
        END IF;
        a := jsonb_path_query_first(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" == 1)');
        IF a IS NULL OR jsonb_path_exists(p, 'strict $.** ? (@."Relation Name" == "pulses" && @."Actual Loops" > 0)') THEN
            RAISE EXCEPTION '%: expected single live aggregate', t.label;
        END IF;
        INSERT INTO probes VALUES (
            t.label,
            coalesce((a #>> '{Sift,Granules,Scanned}')::int, 0),
            coalesce((a #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0),
            coalesce((a #>> '{Sift,Decode Bytes,Decoded Bytes}')::bigint, 0)
        );
        DROP TABLE actual, expected;
    END LOOP;
END $$;

SELECT a.label,
       a.raw,
       a.stored
FROM probes a
ORDER BY a.label;

DO $$
DECLARE bad text;
BEGIN
    IF current_setting('server_version_num')::int < 180000 THEN
        RETURN;
    END IF;
    SELECT string_agg(a.label, ', ' ORDER BY a.label) INTO bad
    FROM probes a
    CROSS JOIN probes b
    WHERE b.label = 'bare'
      AND ((a.label = 'partial' AND NOT (a.decoded > b.decoded * a.raw / b.raw))
           OR (a.label <> 'partial' AND NOT (a.decoded <= b.decoded * a.raw / b.raw)));
    IF bad IS NOT NULL THEN
        RAISE EXCEPTION 'unexpected decoded bytes for: %', bad;
    END IF;
END $$;

ROLLBACK;
DROP TABLE pg_temp.pulses;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
