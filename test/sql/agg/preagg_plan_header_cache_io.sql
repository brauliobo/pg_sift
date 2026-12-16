-- Bounded sweep-resistant header caching for derived sift_preagg planning.
-- Adding compatible sift_preagg candidates past 32 must keep warm planning buffer
-- accesses proportional to added candidates while preserving DML and REINDEX invalidation.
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
    FOR i IN 1..6 LOOP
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
    measures text;
    k int := 0;
    c record;
BEGIN
    FOR c IN SELECT * FROM (VALUES ('one', 0), ('within', 31), ('overflow', 35), ('extra', 39), ('reduced', 1)) x(phase, n) LOOP
        WHILE k < c.n LOOP
            k := k + 1;
            SELECT 'count(*),sum(amplitude),' || string_agg(term, ',' ORDER BY i) INTO measures
            FROM unnest(ARRAY['count(amplitude)', 'min(amplitude)', 'max(amplitude)', 'sum(volts)', 'min(volts)', 'max(volts)'])
            WITH ORDINALITY AS t(term, i)
            WHERE k & (1 << (i - 1)::int) <> 0;
            EXECUTE format(
                'CREATE INDEX pulse_aux_%s ON pulses USING sift_preagg (rack, tick) INCLUDE (amplitude, volts) '
                'WITH (base=''pulse_col'', granularity=''granule'', measures=%L)',
                k, measures
            );
        END LOOP;
        WHILE k > c.n LOOP
            EXECUTE format('DROP INDEX pulse_aux_%s', k);
            k := k - 1;
        END LOOP;
        PERFORM pg_temp.check_planning('all', c.phase, 'SELECT rack, count(*), sum(amplitude) FROM pulses GROUP BY rack');
        PERFORM pg_temp.check_planning('narrow', c.phase, 'SELECT rack, count(*), sum(amplitude) FROM pulses WHERE tick = 13 GROUP BY rack');
    END LOOP;
END $$;

UPDATE pulses SET amplitude = 8000 WHERE seq = 2600;
REINDEX INDEX pulse_target;

SELECT pg_temp.check_planning('all', 'changed', 'SELECT rack, count(*), sum(amplitude) FROM pulses GROUP BY rack');

SELECT count(*) AS verified,
       bool_and(ph + pr IS NOT NULL AND eh + er > 0) AS buffers_ok,
       bool_and(raw = 0 AND stored = CASE label WHEN 'all' THEN 2 ELSE 1 END) FILTER (WHERE phase <> 'changed') AS stored_ok,
       bool_and(raw + stored > 0) FILTER (WHERE phase = 'changed') AS changed_ok
FROM work;

SELECT a.phase,
       a.label,
       a.ph + a.pr <= b.ph + b.pr + 16 AS bounded
FROM work a
JOIN work b USING (label)
WHERE a.phase IN ('overflow', 'extra') AND b.phase = 'within'
ORDER BY a.phase, a.label;

DROP FUNCTION pg_temp.check_planning(text, text, text);
DROP TABLE pulses, work;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
