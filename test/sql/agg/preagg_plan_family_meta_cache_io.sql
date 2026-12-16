-- Reuse cached family metadata on eligible conditional derived sift_preagg summaries
-- during warm planning while invalidating cleanly across DML updates and REINDEX.
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif

SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';

CREATE TEMP TABLE pulses (
    seq int PRIMARY KEY,
    rack int,
    tick int,
    amplitude int,
    volts int
);

INSERT INTO pulses
SELECT i,
       CASE WHEN i % 19 <> 0 THEN i % 9 END,
       i / 1024,
       CASE WHEN i % 23 <> 0 THEN i % 50 END,
       i % 71
FROM generate_series(1, 16384) i;

VACUUM (FREEZE, ANALYZE) pulses;

CREATE INDEX pulse_col ON pulses USING sift_col (seq, rack, tick, amplitude, volts)
    WITH (key_order = 'tick,seq', preagg = 'off');

CREATE INDEX pulse_target ON pulses USING sift_preagg (rack, tick) INCLUDE (amplitude)
    WITH (base = 'pulse_col', granularity = 'granule', measures = 'count(*),sum(amplitude)');

CREATE TEMP TABLE work (
    label text,
    phase text,
    ph int,
    pr int,
    eh int,
    er int,
    stored int,
    raw int
);

CREATE FUNCTION pg_temp.check_planning(label text, phase text, cmd text) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    a jsonb;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE wanted AS ' || cmd INTO j;
    IF jsonb_path_exists(j, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name"=="pulse_col")') THEN
        RAISE EXCEPTION 'accelerated reference % %', label, phase;
    END IF;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    FOR i IN 1..7 LOOP
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || cmd INTO j;
    END LOOP;
    a := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider"=="Sift Aggregate" && @."Actual Loops"==1)');
    IF a IS NULL THEN
        RAISE EXCEPTION 'missing aggregate % %', label, phase;
    END IF;
    INSERT INTO work VALUES (
        label,
        phase,
        (j#>>'{0,Planning,Shared Hit Blocks}')::int + (j#>>'{0,Planning,Local Hit Blocks}')::int,
        (j#>>'{0,Planning,Shared Read Blocks}')::int + (j#>>'{0,Planning,Local Read Blocks}')::int,
        (j#>>'{0,Plan,Shared Hit Blocks}')::int + (j#>>'{0,Plan,Local Hit Blocks}')::int,
        (j#>>'{0,Plan,Shared Read Blocks}')::int + (j#>>'{0,Plan,Local Read Blocks}')::int,
        coalesce((a#>>'{Sift,Granules,Answered From Stored Aggregates}')::int, 0),
        coalesce((a#>>'{Sift,Granules,Scanned}')::int, 0)
    );
    EXECUTE 'CREATE TEMP TABLE got AS ' || cmd;
    IF EXISTS ((TABLE got EXCEPT ALL TABLE wanted) UNION ALL (TABLE wanted EXCEPT ALL TABLE got)) THEN
        RAISE EXCEPTION 'parity % %', label, phase;
    END IF;
    DROP TABLE got, wanted;
END $$;

DO $$
DECLARE
    shape text;
    extras text;
    query text := 'SELECT rack, count(*), sum(amplitude) FROM pulses %s GROUP BY rack';
    slot int;
BEGIN
    FOREACH shape IN ARRAY ARRAY['plain', 'conditional'] LOOP
        FOR slot IN 1..10 LOOP
            IF shape = 'plain' THEN
                SELECT string_agg(term, ',' ORDER BY i) INTO extras
                FROM unnest(ARRAY['count(amplitude)', 'min(amplitude)', 'max(amplitude)', 'sum(volts)'])
                WITH ORDINALITY AS t(term, i)
                WHERE slot & (1 << (i - 1)::int) <> 0;
            ELSE
                extras := format('sum(volts) FILTER (WHERE volts>%s)', slot);
            END IF;
            EXECUTE format(
                'CREATE INDEX pulse_aux_%s ON pulses USING sift_preagg (rack, tick) INCLUDE (amplitude, volts) '
                'WITH (base=''pulse_col'', granularity=''granule'', measures=%L)',
                slot, 'count(*),sum(amplitude),' || extras
            );
        END LOOP;
        PERFORM pg_temp.check_planning('all', shape, format(query, ''));
        PERFORM pg_temp.check_planning('narrow', shape, format(query, 'WHERE tick = 13'));
        IF shape = 'plain' THEN
            FOR slot IN 1..10 LOOP
                EXECUTE format('DROP INDEX pulse_aux_%s', slot);
            END LOOP;
        END IF;
    END LOOP;
END $$;

SELECT pg_temp.check_planning('filtered', 'active', 'SELECT rack, sum(volts) FILTER (WHERE volts > 5) FROM pulses GROUP BY rack');
UPDATE pulses SET volts = 8000, amplitude = 2000 WHERE seq = 7;
SELECT pg_temp.check_planning('filtered', 'updated', 'SELECT rack, sum(volts) FILTER (WHERE volts > 5) FROM pulses GROUP BY rack');
REINDEX INDEX pulse_aux_5;
SELECT pg_temp.check_planning('filtered', 'rebuilt', 'SELECT rack, sum(volts) FILTER (WHERE volts > 5) FROM pulses GROUP BY rack');

SELECT count(*) AS verified,
       bool_and(ph + pr IS NOT NULL AND eh + er > 0 AND raw + stored > 0) AS buffers_ok,
       bool_and(raw = 0 AND stored = CASE label WHEN 'narrow' THEN 1 ELSE 2 END)
           FILTER (WHERE phase IN ('plain', 'conditional', 'active')) AS stored_ok
FROM work;

SELECT a.label,
       a.ph + a.pr <= b.ph + b.pr + 6 AS bounded
FROM work a
JOIN work b USING (label)
WHERE a.phase = 'conditional' AND b.phase = 'plain'
ORDER BY a.label;

DROP FUNCTION pg_temp.check_planning(text, text, text);
DROP TABLE pulses, work;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
