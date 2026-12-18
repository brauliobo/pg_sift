-- Bounded sweep-resistant header caching for derived sift_preagg planning.
-- Adding compatible sift_preagg candidates past 32 must keep warm planning buffer
-- accesses proportional to added candidates while preserving DML and REINDEX invalidation.
\i test/common/sql/agg/preagg/planning_io.sql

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
        PERFORM pg_temp.check_planning('all', c.phase, 'SELECT rack, count(*), sum(amplitude) FROM pulses GROUP BY rack', 6);
        PERFORM pg_temp.check_planning('narrow', c.phase, 'SELECT rack, count(*), sum(amplitude) FROM pulses WHERE tick = 13 GROUP BY rack', 6);
    END LOOP;
END $$;

UPDATE pulses SET amplitude = 8000 WHERE seq = 2600;
REINDEX INDEX pulse_target;

SELECT pg_temp.check_planning('all', 'changed', 'SELECT rack, count(*), sum(amplitude) FROM pulses GROUP BY rack', 6);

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

DROP FUNCTION pg_temp.check_planning(text, text, text, int);
DROP TABLE pulses, work;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
