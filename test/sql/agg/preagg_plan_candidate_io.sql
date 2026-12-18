-- Catalog-level candidate pruning for derived sift_preagg indexes during planning.
-- Unrelated conditional sift_preagg indexes must be rejected before reading their
-- meta/ledger/family pages, while matching candidates remain eligible across DML,
-- DROP INDEX, and re-CREATE INDEX.
\i test/common/sql/agg/preagg/planning_io.sql

DO $$
DECLARE
    stage text;
BEGIN
    FOREACH stage IN ARRAY ARRAY['single', 'many', 'changed', 'removed', 'restored'] LOOP
        IF stage = 'many' THEN
            FOR k IN 1..10 LOOP
                EXECUTE format(
                    'CREATE INDEX pulse_aux_%s ON pulses USING sift_preagg (tick) INCLUDE (volts) '
                    'WITH (base=''pulse_col'', measures=''sum(volts) FILTER (WHERE volts>%s)'')',
                    k, k
                );
            END LOOP;
        ELSIF stage = 'changed' THEN
            UPDATE pulses SET amplitude = 7000, volts = 300 WHERE seq = 8;
        ELSIF stage = 'removed' THEN
            DROP INDEX pulse_target;
        ELSIF stage = 'restored' THEN
            EXECUTE 'CREATE INDEX pulse_target ON pulses USING sift_preagg (rack, tick) INCLUDE (amplitude) '
                    'WITH (base=''pulse_col'', granularity=''granule'', measures=''count(*),sum(amplitude)'')';
        END IF;
        PERFORM pg_temp.check_planning('all', stage, 'SELECT rack, count(*), sum(amplitude) FROM pulses GROUP BY rack', 4);
        PERFORM pg_temp.check_planning('narrow', stage, 'SELECT rack, count(*), sum(amplitude) FROM pulses WHERE tick = 13 GROUP BY rack', 4);
        IF stage IN ('single', 'many') THEN
            PERFORM pg_temp.check_planning('missing', stage, 'SELECT rack, count(*), sum(amplitude) FROM pulses WHERE tick = 99 GROUP BY rack', 4);
        END IF;
        PERFORM pg_temp.check_planning('raw', stage, 'SELECT rack, count(*), max(volts) FROM pulses GROUP BY rack', 4);
        IF stage = 'many' THEN
            PERFORM pg_temp.check_planning('live', stage, 'SELECT tick, sum(volts) FILTER (WHERE volts > 5) FROM pulses GROUP BY tick', 4);
        END IF;
    END LOOP;
END $$;

SELECT count(*) AS verified,
       bool_and(ph + pr IS NOT NULL AND eh + er > 0) AS buffers_ok,
       bool_and(stored > 0) FILTER (WHERE label = 'live') AS live_used,
       bool_and(stored = 2 AND raw = 0) FILTER (WHERE label = 'all' AND phase IN ('single', 'many', 'restored')) AS stored_ok,
       bool_and(stored = 0 AND raw > 0) FILTER (WHERE label = 'all' AND phase = 'removed') AS removed_ok,
       bool_and(raw > 0) FILTER (WHERE label = 'raw') AS raw_ok,
       bool_and(raw + stored = 0) FILTER (WHERE label = 'missing') AS missing_ok
FROM work;

SELECT a.label,
       a.ph + a.pr <= b.ph + b.pr + 4 AS bounded
FROM work a
JOIN work b USING (label)
WHERE a.phase = 'many' AND b.phase = 'single'
ORDER BY a.label;

DROP FUNCTION pg_temp.check_planning(text, text, text, int);
DROP TABLE pulses, work;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
