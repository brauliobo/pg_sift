-- Per-measure FILTER predicate provenance and hybrid stored + residual preagg binding.
-- Covers mixed stored conditional streams + dimension FILTERs, zone-proven residual
-- FILTERs (late, early, aligned, cross-boundary, empty), post-DML updates/deletes,
-- mismatched predicate guard, and dense one-pass control.
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif

CREATE TEMP TABLE pulses (
    seq int PRIMARY KEY,
    bank int NOT NULL,
    stamp date NOT NULL,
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
FROM generate_series(0, 65535) i; -- 65536 rows span 8 default 8192-row granules so per-granule residual FILTER zone proofs exercise mixed stored and raw granules.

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

CREATE TEMP TABLE metrics (
    label text,
    shape text,
    stored int,
    scanned int,
    decoded bigint,
    PRIMARY KEY (label, shape)
);

CREATE FUNCTION pg_temp.check_mix(label text, kind text, pred text)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    base text := 'SELECT bank, sum(volts) v, count(*) n';
    tail text := ' FROM pulses GROUP BY bank';
    q text;
    split text;
    variant text;
    p jsonb;
    diff int;
BEGIN
    IF kind IN ('stream', 'guard') THEN
        base := base || format(', sum(volts) FILTER (WHERE error_no > %s) x',
                               CASE WHEN kind = 'stream' THEN 995 ELSE 994 END);
        q := base || format(', count(*) FILTER (WHERE %s) y', pred) || tail;
        split := format('SELECT bank, v, n, x, coalesce(y, 0) y FROM (%s) a LEFT JOIN
                         (SELECT bank, count(*) y FROM pulses WHERE %s GROUP BY bank) b USING (bank)',
                        base || tail, pred);
    ELSE
        q := base || format(', sum(error_no) FILTER (WHERE %1$s) x,
                              count(DISTINCT channel) FILTER (WHERE %1$s) y', pred) || tail;
        split := format('SELECT bank, v, n, x, coalesce(y, 0) y FROM (%s) a LEFT JOIN
                         (SELECT bank, sum(error_no) x, count(DISTINCT channel) y
                          FROM pulses WHERE %s GROUP BY bank) b USING (bank)',
                        base || tail, pred);
    END IF;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL sift.enable_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE expected AS ' || q INTO p;
    IF jsonb_path_exists(p, 'strict $.** ? (@."Custom Plan Provider" != null)') THEN
        RAISE EXCEPTION '%: reference path', label;
    END IF;
    IF (SELECT count(*) FROM expected) <> 13 OR
       (label IN ('late', 'changed') AND (SELECT count(*) FROM expected WHERE x IS NULL AND y = 0) <>
           CASE WHEN label = 'late' THEN 3 ELSE 2 END) THEN
        RAISE EXCEPTION '%: invalid sample', label;
    END IF;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL sift.enable_scan = on;
    FOREACH variant IN ARRAY ARRAY['one', 'split'] LOOP
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' ||
                CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
                ') CREATE TEMP TABLE actual AS ' ||
                CASE WHEN variant = 'one' THEN q ELSE split END INTO p;
        SELECT count(*) INTO diff FROM
            ((TABLE expected EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE expected)) d;
        IF diff <> 0 THEN
            RAISE EXCEPTION '%/%: % different rows', label, variant, diff;
        END IF;
        IF jsonb_path_exists(p, 'strict $.** ? (@."Relation Name" == "pulses" && @."Actual Loops" > 0)') THEN
            RAISE EXCEPTION '%/%: ordinary scan', label, variant;
        END IF;
        INSERT INTO metrics
        SELECT label, variant,
               sum(coalesce((a #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0) * loops),
               sum(coalesce((a #>> '{Sift,Granules,Scanned}')::int, 0) * loops),
               sum(coalesce((a #>> '{Sift,Decode Bytes,Decoded Bytes}')::bigint, 0) * loops)
        FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" > 0)') a,
             LATERAL (SELECT (a ->> 'Actual Loops')::int loops) l;
        DROP TABLE actual;
    END LOOP;
    DROP TABLE expected;
END $$;

SELECT pg_temp.check_mix(label, kind, pred) FROM (VALUES
    ('stream',   'stream',   'stamp >= DATE ''2011-03-05'''),
    ('mismatch', 'guard',    'stamp >= DATE ''2011-03-05'''),
    ('late',     'residual', 'stamp >= DATE ''2011-03-05'''),
    ('early',    'residual', 'stamp < DATE ''2011-01-02'''),
    ('aligned',  'residual', 'stamp >= DATE ''2011-02-26'''),
    ('cross',    'residual', 'stamp BETWEEN DATE ''2011-02-25'' AND DATE ''2011-02-26'''),
    ('empty',    'residual', 'stamp > DATE ''2011-03-05'''),
    ('dense',    'residual', 'stamp >= DATE ''2011-01-01''')
) t(label, kind, pred);

UPDATE pulses SET stamp = DATE '2011-03-05', error_no = 997, volts = 10, channel = 42 WHERE seq = 7;
DELETE FROM pulses WHERE seq = 65532;
SELECT pg_temp.check_mix('changed',        'residual', 'stamp >= DATE ''2011-03-05''');
SELECT pg_temp.check_mix('changed_stream', 'stream',   'stamp >= DATE ''2011-03-05''');

CREATE TEMP VIEW checks AS
SELECT a.label, a.stored, a.scanned, a.decoded,
       b.stored AS split_stored, b.scanned AS split_scanned, b.decoded AS split_decoded,
       a.scanned <= b.scanned AND a.stored + a.scanned <= b.stored + b.scanned AND
       (current_setting('server_version_num')::int < 180000 OR a.decoded <= b.decoded OR
        (a.stored + a.scanned < b.stored + b.scanned AND a.scanned > 0 AND
         a.decoded < (SELECT decoded FROM metrics WHERE label = 'dense' AND shape = 'one'))) AS bounded
FROM metrics a
JOIN metrics b USING (label)
WHERE a.shape = 'one' AND b.shape = 'split';

SELECT label, stored, scanned,
       CASE
           WHEN label = 'mismatch' THEN scanned > 0
           WHEN label = 'dense' THEN stored = 0 AND scanned <= split_scanned
           ELSE bounded
       END AS ok
FROM checks
ORDER BY label;

SELECT count(*) AS pairs_checked,
       bool_and(bounded) FILTER (WHERE label NOT IN ('mismatch', 'dense')) AS all_bounded,
       bool_and(scanned > 0) FILTER (WHERE label = 'mismatch') AS mismatch_ok,
       bool_and(stored = 0 AND scanned <= split_scanned) FILTER (WHERE label = 'dense') AS dense_ok
FROM checks;

ROLLBACK;
DROP TABLE pg_temp.pulses;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
