-- Normalized conditional CASE WHEN p THEN v END aggregate binding against stored and hybrid sift_preagg.
-- Verifies that MIN/MAX/AVG/SUM/COUNT/COUNT(DISTINCT) and ORDER BY alias/ordinal top-K aggregates
-- match equivalent FILTER (WHERE p) eligibility and work bounds while preserving non-NULL ELSE,
-- guarded/exposed division (22012), NULLs, and deterministic ordering.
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
FROM generate_series(0, 65535) i; -- 65536 rows span 8 default 8192-row granules so stored and hybrid preagg work matches equivalent FILTER.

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
    rows_out int,
    stored int,
    scanned int,
    decoded bigint,
    PRIMARY KEY (label, shape)
);

CREATE FUNCTION pg_temp.check_cond(
    label text,
    measure text,
    pred text,
    val text DEFAULT 'volts',
    ordering text DEFAULT ''
) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    header text := 'SELECT bank, count(*) n, sum(volts) total, ';
    variant text;
    stmt text;
    p jsonb;
    diff int;
    variants text[] := ARRAY['native', 'branch', 'filter'];
BEGIN
    FOREACH variant IN ARRAY variants LOOP
        stmt := header || format(
            measure,
            CASE WHEN variant = 'filter' THEN val ELSE format('CASE WHEN %s THEN %s END', pred, val) END,
            CASE WHEN variant = 'filter' THEN format(' FILTER (WHERE %s)', pred) ELSE '' END
        ) || ' x FROM pulses GROUP BY bank ' || ordering;

        IF variant = 'native' THEN
            SET LOCAL sift.enable_agg = off;
            SET LOCAL sift.enable_col_scan = off;
            SET LOCAL sift.enable_scan = off;
            EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE expected AS ' || stmt INTO p;
            IF jsonb_path_exists(p, 'strict $.** ? (@."Custom Plan Provider" != null || @."Index Name" == "pulse_col")') THEN
                RAISE EXCEPTION '%: reference path', label;
            END IF;
            IF (label = 'empty' AND EXISTS (SELECT FROM expected WHERE x IS NOT NULL)) OR
               (label = 'min' AND (SELECT count(*) FROM expected WHERE x IS NULL) <> 3) OR
               (label = 'fallback' AND EXISTS (SELECT FROM expected WHERE x IS DISTINCT FROM -1)) OR
               (label LIKE '%rank' AND (SELECT count(*) FROM expected) <> 3) OR
               (label = 'unknown' AND (SELECT count(*) FROM expected WHERE x IS NULL) <> 4) THEN
                RAISE EXCEPTION '%: invalid control', label;
            END IF;
            SET LOCAL sift.enable_agg = on;
            SET LOCAL sift.enable_col_scan = on;
            SET LOCAL sift.enable_scan = on;
            CONTINUE;
        END IF;

        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' ||
                CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
                ') CREATE TEMP TABLE actual AS ' || stmt INTO p;
        SELECT count(*) INTO diff FROM
            ((TABLE expected EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE expected)) d;
        IF ordering <> '' AND ARRAY(SELECT bank FROM expected ORDER BY ctid) <> ARRAY(SELECT bank FROM actual ORDER BY ctid) THEN
            RAISE EXCEPTION '%/%: changed order', label, variant;
        END IF;
        IF diff <> 0 THEN
            RAISE EXCEPTION '%/%: % different rows', label, variant, diff;
        END IF;
        IF jsonb_path_exists(p, 'strict $.** ? (@."Relation Name" == "pulses" && @."Actual Loops" > 0)') THEN
            RAISE EXCEPTION '%/%: ordinary scan', label, variant;
        END IF;
        INSERT INTO metrics
        SELECT label, variant, (SELECT count(*) FROM actual),
               sum(coalesce((a #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0) * loops),
               sum(coalesce((a #>> '{Sift,Granules,Scanned}')::int, 0) * loops),
               sum(coalesce((a #>> '{Sift,Decode Bytes,Decoded Bytes}')::bigint, 0) * loops)
        FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" > 0)') a,
             LATERAL (SELECT (a ->> 'Actual Loops')::int loops) l;
        DROP TABLE actual;
    END LOOP;
    DROP TABLE expected;
END $$;

DO $$
DECLARE
    late text := 'stamp >= DATE ''2011-03-05''';
    top3 text := 'ORDER BY x DESC NULLS LAST, bank LIMIT 3';
    stream text := 'error_no > 995';
    enabled text;
BEGIN
    PERFORM pg_temp.check_cond('min',           'min(%1$s)%2$s', late);
    PERFORM pg_temp.check_cond('max',           'max(%1$s)%2$s', late);
    PERFORM pg_temp.check_cond('avg',           'avg(%1$s)%2$s', late);
    PERFORM pg_temp.check_cond('multiple',      'avg(%1$s)%2$s, min(%1$s)%2$s, max(%1$s)%2$s', late);
    PERFORM pg_temp.check_cond('distinct',      'count(DISTINCT %1$s)%2$s', late, 'channel');
    PERFORM pg_temp.check_cond('empty',         'max(%1$s)%2$s', 'stamp > DATE ''2011-03-05''');
    PERFORM pg_temp.check_cond('fallback',      'min(CASE WHEN stamp >= DATE ''2011-03-05'' THEN volts ELSE -1 END)', late);
    PERFORM pg_temp.check_cond('unknown',       'avg(%1$s)%2$s', stream);
    PERFORM pg_temp.check_cond('sum',           'sum(%1$s)%2$s', late);
    PERFORM pg_temp.check_cond('sum_rank',      'sum(%1$s)%2$s', late, 'volts', top3);
    PERFORM pg_temp.check_cond('stream',        'sum(%1$s)%2$s', stream);
    PERFORM pg_temp.check_cond('stream_rank',   'sum(%1$s)%2$s', stream, 'volts', top3);
    PERFORM pg_temp.check_cond('count_rank',    'count(%1$s)%2$s', late, 'volts', 'ORDER BY 4 ASC NULLS FIRST, bank LIMIT 3');
    PERFORM pg_temp.check_cond('residual',      'sum(%1$s)%2$s', late, 'error_no');
    PERFORM pg_temp.check_cond('residual_rank', 'sum(%1$s)%2$s', late, 'error_no', top3);
    PERFORM pg_temp.check_cond('guarded',       'min(%1$s)%2$s', 'seq <> 7', '1 / (seq - 7)');

    FOREACH enabled IN ARRAY ARRAY['off', 'on'] LOOP
        PERFORM set_config('sift.enable_agg', enabled, true);
        PERFORM set_config('sift.enable_col_scan', enabled, true);
        PERFORM set_config('sift.enable_scan', enabled, true);
        BEGIN
            EXECUTE 'SELECT min(CASE WHEN seq = 7 THEN 1 / (seq - 7) END) FROM pulses GROUP BY bank';
            RAISE EXCEPTION 'Expected division by zero with aggregation %', enabled;
        EXCEPTION WHEN division_by_zero THEN NULL;
        END;
    END LOOP;
END $$;

CREATE TEMP VIEW checks AS
SELECT a.label, a.rows_out, a.stored, a.scanned, a.decoded,
       b.stored AS ref_stored, b.scanned AS ref_scanned, b.decoded AS ref_decoded,
       a.scanned <= b.scanned AND a.stored + a.scanned <= b.stored + b.scanned AND
       (current_setting('server_version_num')::int < 180000 OR a.decoded <= b.decoded) AS bounded
FROM metrics a
JOIN metrics b USING (label)
WHERE a.shape = 'branch' AND b.shape = 'filter';

SELECT label, rows_out, stored, scanned, ref_stored, ref_scanned, bounded
FROM checks
ORDER BY label;

SELECT count(*) AS pairs_checked,
       bool_and(bounded) FILTER (WHERE label NOT IN ('guarded', 'fallback')) AS all_bounded,
       bool_and(stored = 0 AND scanned = ref_scanned) FILTER (WHERE label IN ('guarded', 'fallback')) AS controls_ok
FROM checks;

ROLLBACK;
DROP TABLE pg_temp.pulses;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
