-- Proven-idempotent builtin integer MIN(DISTINCT ...) / MAX(DISTINCT ...) normalization against Format 2 derived sift_preagg.
-- Verifies that builtin int2/int4/int8 extrema with DISTINCT use stored summaries with zero decode across
-- pairs, FILTER, ORDER BY LIMIT, HAVING, mixed COUNT(DISTINCT), and all-NULL groups, while preserving
-- DISTINCT-sensitive aggregates, guarded/exposed division (22012), and non-integer representation parity.
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif

CREATE TEMP TABLE packets (
    seq int PRIMARY KEY,
    rack int,
    pulse int,
    small_amp smallint,
    amplitude int,
    big_amp bigint,
    num_amp numeric,
    flt_amp double precision
);

INSERT INTO packets
SELECT i,
       CASE WHEN i % 97 <> 0 THEN i % 11 END,
       i / 1024,
       CASE WHEN i % 11 <> 2 AND i % 19 <> 0 THEN ((i % 103) - 5)::smallint END,
       CASE WHEN i % 11 <> 2 AND i % 19 <> 0 THEN (i % 103) - 5 END,
       CASE WHEN i % 11 <> 2 AND i % 19 <> 0 THEN ((i % 103) - 5)::bigint * 1000000000 END,
       CASE WHEN i % 11 <> 2 THEN CASE WHEN i % 2 = 0 THEN 1.0::numeric ELSE 1.00::numeric END END,
       CASE WHEN i % 11 <> 2 THEN CASE WHEN i % 2 = 0 THEN '-0.0'::double precision ELSE '0.0'::double precision END END
FROM generate_series(0, 16383) i;

VACUUM (FREEZE, ANALYZE) packets;

BEGIN;
SET LOCAL client_min_messages = warning;
SET LOCAL sift.async_maintenance = off;
SET LOCAL work_mem = '32MB';
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL max_parallel_maintenance_workers = 0;
SET LOCAL jit = off;

CREATE INDEX packet_col ON packets USING sift_col (seq, rack, pulse, small_amp, amplitude, big_amp, num_amp, flt_amp)
    WITH (key_order = 'pulse,seq', preagg = 'off');

CREATE INDEX packet_agg ON packets USING sift_preagg (rack, pulse) INCLUDE (small_amp, amplitude, big_amp, flt_amp)
    WITH (base = 'packet_col', granularity = 'granule',
          measures = 'count(*), sum(amplitude), count(amplitude), min(small_amp), max(small_amp), min(amplitude), max(amplitude), min(big_amp), max(big_amp), min(flt_amp), max(flt_amp)');

CREATE TEMP TABLE metrics (
    label text,
    alt bool,
    rows_out int,
    stored int,
    scanned int,
    decoded bigint,
    PRIMARY KEY (label, alt)
);

CREATE FUNCTION pg_temp.probe(label text, original text, optimized text DEFAULT NULL, ordered bool DEFAULT false) RETURNS void LANGUAGE plpgsql AS $$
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
        IF ordered AND ARRAY(SELECT rack FROM wanted ORDER BY ctid) IS DISTINCT FROM ARRAY(SELECT rack FROM got ORDER BY ctid) THEN
            RAISE EXCEPTION '%/%: changed order', label, v;
        END IF;
        a := jsonb_path_query_first(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" == 1)');
        IF a IS NULL OR jsonb_path_exists(p, 'strict $.** ? (@."Relation Name" == "packets" && @."Actual Loops" > 0)') THEN
            RAISE EXCEPTION '%/%: inactive aggregate', label, v;
        END IF;
        INSERT INTO metrics
        SELECT label, v = 2, count(*),
               coalesce((a #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0),
               coalesce((a #>> '{Sift,Granules,Scanned}')::int, 0),
               coalesce((a #>> '{Sift,Decode Bytes,Decoded Bytes}')::bigint, 0)
        FROM got;
        DROP TABLE got;
    END LOOP;
    DROP TABLE wanted;
END $$;

DO $$
DECLARE
    t record;
    s text;
    mode text;
BEGIN
    FOR t IN SELECT * FROM (VALUES
        ('pair',   'min(DISTINCT amplitude), max(DISTINCT amplitude)', '', false),
        ('int2',   'min(DISTINCT small_amp), max(DISTINCT small_amp)', '', false),
        ('int8',   'min(DISTINCT big_amp), max(DISTINCT big_amp)', '', false),
        ('filter', 'min(DISTINCT amplitude) FILTER (WHERE pulse >= 12), sum(amplitude)', '', false),
        ('rank',   'max(DISTINCT amplitude) AS peak', 'ORDER BY peak DESC NULLS LAST, rack LIMIT 4', true),
        ('having', 'count(*)', 'HAVING min(DISTINCT amplitude) IS NOT NULL', false),
        ('mixed',  'min(DISTINCT amplitude), count(DISTINCT pulse)', '', false),
        ('both',   'min(DISTINCT amplitude) AS dmin, min(amplitude) AS pmin', '', false)
    ) x(label, expr, tail, ordered) LOOP
        s := format('SELECT rack, %s FROM packets GROUP BY rack %s', t.expr, t.tail);
        PERFORM pg_temp.probe(t.label, s, regexp_replace(s, 'DISTINCT (small_amp|amplitude|big_amp)', '\1', 'g'), t.ordered);
    END LOOP;

    PERFORM pg_temp.probe('duplicates', 'SELECT rack, sum(DISTINCT amplitude), avg(DISTINCT amplitude), count(DISTINCT amplitude) FROM packets GROUP BY rack');
    PERFORM pg_temp.probe('guard', 'SELECT rack, min(DISTINCT 100 / (seq - 21)) FILTER (WHERE seq <> 21) FROM packets GROUP BY rack');
    PERFORM pg_temp.probe('numeric', 'SELECT rack, min(DISTINCT num_amp), max(DISTINCT num_amp) FROM packets GROUP BY rack');
    PERFORM pg_temp.probe('float8', 'SELECT rack, min(DISTINCT flt_amp), max(DISTINCT flt_amp) FROM packets GROUP BY rack');

    FOREACH mode IN ARRAY ARRAY['off', 'on'] LOOP
        PERFORM set_config('sift.enable_agg', mode, true);
        PERFORM set_config('sift.enable_scan', mode, true);
        PERFORM set_config('sift.enable_col_scan', mode, true);
        BEGIN
            EXECUTE 'SELECT rack, max(DISTINCT 100 / (seq - 21)) FROM packets GROUP BY rack';
            RAISE EXCEPTION 'Missing division_by_zero with mode %', mode;
        EXCEPTION WHEN division_by_zero THEN NULL;
        END;
    END LOOP;
END $$;

SELECT a.label, a.rows_out, a.stored, a.scanned,
       b.stored AS ref_stored, b.scanned AS ref_scanned,
       a.scanned <= b.scanned AND a.stored + a.scanned <= b.stored + b.scanned AND
       (current_setting('server_version_num')::int < 180000 OR a.decoded <= b.decoded) AS bounded
FROM metrics a
JOIN metrics b USING (label)
WHERE NOT a.alt AND b.alt
ORDER BY a.label;

SELECT label, rows_out, stored, scanned
FROM metrics
WHERE label IN ('duplicates', 'guard', 'numeric', 'float8')
ORDER BY label;

ROLLBACK;
DROP TABLE pg_temp.packets;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
