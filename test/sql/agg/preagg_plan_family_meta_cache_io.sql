-- Reuse cached family metadata on eligible conditional derived sift_preagg summaries
-- during warm planning while invalidating cleanly across DML updates and REINDEX.
\i test/common/sql/agg/preagg/planning_io.sql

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
        PERFORM pg_temp.check_planning('all', shape, format(query, ''), 7);
        PERFORM pg_temp.check_planning('narrow', shape, format(query, 'WHERE tick = 13'), 7);
        IF shape = 'plain' THEN
            FOR slot IN 1..10 LOOP
                EXECUTE format('DROP INDEX pulse_aux_%s', slot);
            END LOOP;
        END IF;
    END LOOP;
END $$;

SELECT pg_temp.check_planning('filtered', 'active', 'SELECT rack, sum(volts) FILTER (WHERE volts > 5) FROM pulses GROUP BY rack', 7);
UPDATE pulses SET volts = 8000, amplitude = 2000 WHERE seq = 7;
SELECT pg_temp.check_planning('filtered', 'updated', 'SELECT rack, sum(volts) FILTER (WHERE volts > 5) FROM pulses GROUP BY rack', 7);
REINDEX INDEX pulse_aux_5;
SELECT pg_temp.check_planning('filtered', 'rebuilt', 'SELECT rack, sum(volts) FILTER (WHERE volts > 5) FROM pulses GROUP BY rack', 7);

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

DROP FUNCTION pg_temp.check_planning(text, text, text, int);
DROP TABLE pulses, work;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
