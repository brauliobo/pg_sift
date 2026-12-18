-- Normalized nullable measure binding against Format 2 derived sift_preagg.
-- Verifies COUNT(*) FILTER (WHERE v IS NOT NULL / IS NULL), redundant same-arg
-- IS NOT NULL filter elision on strict NULL-ignoring builtins, and integer
-- SUM(1) / SUM(COALESCE(v, 0)) reuse stored measures while preserving return
-- types, cross-input predicates, OR clauses, guarded/exposed errors, and
-- empty scalar / GROUPING SETS NULL semantics.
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
FROM generate_series(0, 16383) i;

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
          measures = 'count(*), sum(amplitude), count(amplitude), min(amplitude), max(amplitude)');

CREATE TEMP TABLE metrics (
    label text,
    alt bool,
    rows_out int,
    raw int,
    stored int,
    decoded bigint,
    PRIMARY KEY (label, alt)
);

CREATE FUNCTION pg_temp.probe(label text, original text, optimized text DEFAULT NULL)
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
                RAISE EXCEPTION '%: accelerated reference', label;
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
            RAISE EXCEPTION '%/%: changed result', label, v;
        END IF;
        a := jsonb_path_query_first(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" == 1)');
        IF a IS NULL OR jsonb_path_exists(p, 'strict $.** ? (@."Relation Name" == "packets" && @."Actual Loops" > 0)') THEN
            RAISE EXCEPTION '%/%: inactive aggregate', label, v;
        END IF;
        INSERT INTO metrics
        SELECT label, v = 2, count(*),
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
    mode text;
    q text := 'SELECT rack, %s FROM packets GROUP BY rack';
BEGIN
    FOR t IN SELECT * FROM (VALUES
        ('present',       'count(*) FILTER (WHERE amplitude IS NOT NULL)',              'count(amplitude)'),
        ('missing',       'count(*) FILTER (WHERE amplitude IS NULL)',                  'count(*) - count(amplitude)'),
        ('keep',          'sum(amplitude) FILTER (WHERE amplitude IS NOT NULL)',        'sum(amplitude)'),
        ('ignore',        'avg(amplitude) FILTER (WHERE amplitude IS NOT NULL)',        'avg(amplitude)'),
        ('nullable',      'count(amplitude) FILTER (WHERE amplitude IS NOT NULL)',      'count(amplitude)'),
        ('extreme',       'min(amplitude) FILTER (WHERE amplitude IS NOT NULL)',        'min(amplitude)'),
        ('max_extreme',   'max(amplitude) FILTER (WHERE amplitude IS NOT NULL)',        'max(amplitude)'),
        ('range',         'count(*) FILTER (WHERE amplitude IS NOT NULL AND pulse>=8)', 'count(amplitude) FILTER (WHERE pulse>=8)'),
        ('missing_range', 'count(*) FILTER (WHERE amplitude IS NULL AND pulse>=8)',     'count(*) FILTER (WHERE pulse>=8) - count(amplitude) FILTER (WHERE pulse>=8)'),
        ('combined',      'sum(amplitude), count(*) FILTER (WHERE amplitude IS NULL)',  'sum(amplitude), count(*) - count(amplitude)'),
        ('fill',          'sum(coalesce(amplitude, 0))',                                'coalesce(sum(amplitude), 0)'),
        ('constant',      'sum(1)',                                                     'count(*)')
    ) x(label, measures, normal) LOOP
        PERFORM pg_temp.probe(t.label, format(q, t.measures), format(q, t.normal));
    END LOOP;

    PERFORM pg_temp.probe(
        'constant_rank',
        'SELECT rack, sum(1) s FROM packets GROUP BY rack ORDER BY s DESC, rack LIMIT 4',
        'SELECT rack, count(*) s FROM packets GROUP BY rack ORDER BY s DESC, rack LIMIT 4'
    );

    -- Negative and soundness controls.
    PERFORM pg_temp.probe('other',          format(q, 'count(watts) FILTER (WHERE amplitude IS NOT NULL)'));
    PERFORM pg_temp.probe('or_null',        format(q, 'sum(amplitude) FILTER (WHERE amplitude IS NULL OR pulse >= 9)'));
    PERFORM pg_temp.probe('empty',          'SELECT sum(coalesce(amplitude, 0)), sum(1) AS ones FROM packets WHERE pulse >= 64');
    PERFORM pg_temp.probe('gsets_empty',    'SELECT rack, sum(coalesce(amplitude, 0)), sum(1) AS ones FROM packets WHERE pulse >= 64 GROUP BY GROUPING SETS ((rack), ())');
    PERFORM pg_temp.probe('gsets_nonempty', 'SELECT rack, sum(coalesce(amplitude, 0)), sum(1) AS ones, count(*) FILTER (WHERE amplitude IS NULL) AS nulls FROM packets GROUP BY GROUPING SETS ((rack), ())');
    PERFORM pg_temp.probe('guard',          format(q, 'sum(7 / (seq - 2)) FILTER (WHERE amplitude IS NOT NULL)'));
    PERFORM pg_temp.probe('guard_and',      format(q, 'count(*) FILTER (WHERE amplitude IS NOT NULL AND 7 / (seq - 2) > 0)'));

    FOREACH mode IN ARRAY ARRAY['off', 'on'] LOOP
        PERFORM set_config('sift.enable_agg', mode, true);
        PERFORM set_config('sift.enable_scan', mode, true);
        PERFORM set_config('sift.enable_col_scan', mode, true);
        BEGIN
            EXECUTE 'SELECT rack, count(7 / (seq - 3)) FILTER (WHERE amplitude IS NOT NULL) FROM packets GROUP BY rack';
            RAISE EXCEPTION 'Missing error %', mode;
        EXCEPTION WHEN division_by_zero THEN NULL;
        END;
    END LOOP;
END $$;

-- Return type preservation.
SELECT pg_typeof(sum(1)) AS sum_int4_type,
       pg_typeof(sum(1::bigint)) AS sum_int8_type,
       pg_typeof(sum(coalesce(amplitude, 0))) AS sum_coal_type
FROM packets;

CREATE TEMP VIEW pairs AS
SELECT a.label, a.rows_out, a.raw, a.stored, a.decoded,
       b.raw AS ref_raw, b.stored AS ref_stored, b.decoded AS ref_decoded,
       a.raw <= b.raw AND a.raw + a.stored <= b.raw + b.stored AND
       (current_setting('server_version_num')::int < 180000 OR a.decoded <= b.decoded) AS bounded
FROM metrics a
JOIN metrics b USING (label)
WHERE NOT a.alt AND b.alt;

SELECT label, rows_out, raw, stored, ref_raw, ref_stored, bounded
FROM pairs
ORDER BY label;

SELECT count(*) AS total_runs,
       (SELECT count(*) FROM pairs) AS pairs_checked,
       (SELECT bool_and(bounded) FROM pairs) AS all_bounded
FROM metrics;

ROLLBACK;
DROP TABLE pg_temp.packets;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
