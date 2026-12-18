-- Safe HAVING-implied shared aggregate FILTER pushdown into scan and stored sift_preagg selection.
-- Verifies that when all observable measures share a safe aggregate FILTER and HAVING rejects
-- groups with zero qualifying rows, scan and summary work match the equivalent WHERE form while
-- retaining HAVING and preserving unfiltered measures, zero-accepting/disjunctive HAVING,
-- global/grouping-set aggregates, and guarded/exposed division-by-zero (22012) semantics.
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif

CREATE TEMP TABLE packets (
    seq int PRIMARY KEY,
    rack int,
    pulse int,
    amplitude int,
    watts int
);

INSERT INTO packets
SELECT i,
       CASE WHEN i % 97 <> 0 THEN i % 11 END,
       i / 1024,
       CASE WHEN i % 11 <> 2 AND i % 19 <> 0 THEN (i % 103) - 5 END,
       CASE WHEN i % 29 <> 2 THEN i % 79 END
FROM generate_series(0, 65535) i; -- 65536 rows span 8 default 8192-row granules so HAVING-implied FILTER pushdown exercises prefix/suffix, threshold, empty, and raw granules.

VACUUM (FREEZE, ANALYZE) packets;

BEGIN;
SET LOCAL client_min_messages = warning;
SET LOCAL sift.async_maintenance = off;
SET LOCAL work_mem = '32MB';
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL max_parallel_maintenance_workers = 0;
SET LOCAL jit = off;

CREATE INDEX packet_col ON packets USING sift_col (seq, rack, pulse, amplitude, watts)
    WITH (key_order = 'pulse,seq', preagg = 'off');

CREATE INDEX packet_agg ON packets USING sift_preagg (rack, pulse) INCLUDE (amplitude)
    WITH (base = 'packet_col', granularity = 'granule',
          measures = 'count(*),sum(amplitude),count(amplitude),min(amplitude),max(amplitude)');

CREATE TEMP TABLE metrics (
    layout text,
    label text,
    alt bool,
    n int,
    raw int,
    stored int,
    decoded bigint
);

CREATE FUNCTION pg_temp.probe(layout text, label text, original text, optimized text DEFAULT NULL)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    p jsonb;
    a jsonb;
    q text;
    v int;
BEGIN
    FOR v IN 0..(CASE WHEN optimized IS NULL THEN 1 ELSE 2 END) LOOP
        q := CASE WHEN v = 2 THEN optimized ELSE original END;
        IF v = 0 THEN
            SET LOCAL sift.enable_agg = off;
            SET LOCAL sift.enable_scan = off;
            SET LOCAL sift.enable_col_scan = off;
            EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE wanted AS ' || q INTO p;
            IF jsonb_path_exists(p, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name" == "packet_col")') THEN
                RAISE EXCEPTION '%/%: accelerated reference', layout, label;
            END IF;
            SET LOCAL sift.enable_agg = on;
            SET LOCAL sift.enable_scan = on;
            SET LOCAL sift.enable_col_scan = on;
            CONTINUE;
        END IF;
        EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON' ||
                CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
                ') CREATE TEMP TABLE got AS ' || q INTO p;
        IF EXISTS ((TABLE got EXCEPT ALL TABLE wanted) UNION ALL (TABLE wanted EXCEPT ALL TABLE got)) THEN
            RAISE EXCEPTION '%/%/%: changed result', layout, label, v;
        END IF;
        a := jsonb_path_query_first(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" == 1)');
        IF a IS NULL OR jsonb_path_exists(p, 'strict $.** ? (@."Relation Name" == "packets" && @."Actual Loops" > 0)') THEN
            RAISE EXCEPTION '%/%/%: inactive aggregate', layout, label, v;
        END IF;
        INSERT INTO metrics
        SELECT layout,
               label,
               v = 2,
               count(*),
               coalesce((a #>> '{Sift,Granules,Scanned}')::int, 0),
               coalesce((a #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0),
               coalesce((a #>> '{Sift,Decode Bytes,Decoded Bytes}')::bigint, 0)
        FROM got;
        DROP TABLE got;
    END LOOP;
    DROP TABLE wanted;
END $$;

DO $$
DECLARE
    t record;
    m text;
    cond text;
    layout text;
    mode text;
BEGIN
    FOREACH layout IN ARRAY ARRAY['preagg', 'raw'] LOOP
        IF layout = 'raw' THEN
            DROP INDEX pg_temp.packet_agg;
        END IF;
        FOR t IN SELECT * FROM (VALUES
            ('suffix',    'pulse >= 56', 'sum(amplitude)@',                         'count(*)@ > 0'),
            ('prefix',    'pulse < 2',   'min(amplitude)@, max(amplitude)@',        'count(*)@ >= 1'),
            ('threshold', 'pulse >= 62', 'count(*)@, avg(amplitude)@',              'count(*)@ >= 4'),
            ('nonnull',   'pulse >= 62', 'sum(amplitude)@, count(amplitude)@',      'count(amplitude)@ > 0'),
            ('positive',  'pulse >= 62', 'sum(amplitude)@',                         'sum(amplitude)@ > 1'),
            ('raw',       'pulse >= 62', 'sum(watts)@',                             'count(*)@ > 0'),
            ('subset',    'pulse >= 62', 'count(*)@, count(DISTINCT watts)@ AS k',  'count(*)@ > 0'),
            ('empty',     'pulse >= 64', 'max(amplitude)@',                         'count(*)@ > 0')
        ) x(label, pred, measures, having_test) LOOP
            m := format('SELECT rack, %s FROM packets GROUP BY rack HAVING %s', t.measures, t.having_test);
            cond := format(' FILTER (WHERE %s)', t.pred);
            PERFORM pg_temp.probe(
                layout,
                t.label,
                replace(m, '@', cond),
                replace(format('SELECT rack, %s FROM packets WHERE %s GROUP BY rack HAVING %s',
                               t.measures, t.pred, t.having_test), '@', '')
            );
        END LOOP;
        PERFORM pg_temp.probe(layout, 'different',
            'SELECT rack, count(*) FROM packets GROUP BY rack HAVING count(*) FILTER (WHERE pulse >= 62) > 0');
        PERFORM pg_temp.probe(layout, 'zero',
            'SELECT rack, count(*) FILTER (WHERE pulse > 63) FROM packets GROUP BY rack HAVING count(*) FILTER (WHERE pulse > 63) = 0');
        PERFORM pg_temp.probe(layout, 'disjunction',
            'SELECT rack, count(*) FILTER (WHERE pulse > 63) FROM packets GROUP BY rack HAVING count(*) FILTER (WHERE pulse > 63) > 0 OR rack = 2');
        PERFORM pg_temp.probe(layout, 'global',
            'SELECT sum(amplitude) FILTER (WHERE pulse >= 62) FROM packets HAVING count(*) FILTER (WHERE pulse >= 62) > 0');
        PERFORM pg_temp.probe(layout, 'gsets',
            'SELECT rack, sum(amplitude) FILTER (WHERE pulse >= 62) FROM packets GROUP BY GROUPING SETS ((rack), ()) HAVING count(*) FILTER (WHERE pulse >= 62) > 0');
        PERFORM pg_temp.probe(layout, 'guard',
            'SELECT rack, sum(100 / (seq - 7)) FILTER (WHERE pulse >= 62) FROM packets GROUP BY rack HAVING count(*) FILTER (WHERE pulse >= 62) > 0');
        FOREACH mode IN ARRAY ARRAY['off', 'on'] LOOP
            PERFORM set_config('sift.enable_agg', mode, true);
            PERFORM set_config('sift.enable_scan', mode, true);
            PERFORM set_config('sift.enable_col_scan', mode, true);
            BEGIN
                EXECUTE 'SELECT rack, sum(100 / (seq - 7)) FROM packets GROUP BY rack HAVING count(*) FILTER (WHERE pulse >= 62) > 0';
                RAISE EXCEPTION 'Missing error %/%', layout, mode;
            EXCEPTION WHEN division_by_zero THEN NULL;
            END;
        END LOOP;
    END LOOP;
END $$;

SELECT a.layout,
       a.label,
       a.n,
       a.raw,
       a.stored,
       a.raw <= b.raw AND a.raw + a.stored <= b.raw + b.stored AND
       (current_setting('server_version_num')::int < 180000 OR a.decoded <= b.decoded) AS bounded
FROM metrics a
JOIN metrics b USING (layout, label)
WHERE NOT a.alt AND b.alt
ORDER BY a.layout, a.label;

SELECT layout, count(*) AS matched
FROM metrics
GROUP BY layout
ORDER BY layout;

ROLLBACK;
DROP TABLE pg_temp.packets;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
