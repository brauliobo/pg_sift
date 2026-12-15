SET client_min_messages = error;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname='pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.async_maintenance = off;
CREATE TEMP TABLE probes (seq integer PRIMARY KEY, bank int, beam int, stamp date);
INSERT INTO probes
SELECT i, i % 8, i % 100, date '2011-03-01' + i % 90 FROM generate_series(1,4096) i;
CREATE INDEX probe_col ON probes USING sift_col (seq, bank, beam, stamp);
VACUUM (FREEZE, ANALYZE) probes;
CREATE FUNCTION pg_temp.wave(depth int) RETURNS text LANGUAGE sql AS $$
 SELECT format($q$
    WITH s0 AS (
        SELECT bank, beam, 'early' AS epoch FROM probes WHERE stamp BETWEEN DATE '2011-03-01' AND DATE '2011-03-31'
        UNION ALL
        SELECT bank, beam, 'late' FROM probes WHERE stamp BETWEEN DATE '2011-04-01' AND DATE '2011-04-30'
    ), %s
    SELECT epoch, bank, count(*) AS pulses, sum(beam) AS power FROM s%s GROUP BY epoch, bank
 $q$, string_agg(format('s%s AS (SELECT bank, beam, epoch FROM s%s)',i,i-1), ', ' ORDER BY i), depth)
 FROM generate_series(1,depth) i
$$;

CREATE TEMP TABLE trials (scenario text PRIMARY KEY, stmt text, retained text);
INSERT INTO trials VALUES
    ('short', pg_temp.wave(2), NULL),
    ('deep', pg_temp.wave(48), NULL),
    ('shadow', $q$
        WITH seed AS (SELECT bank, beam FROM probes),
             shelf AS MATERIALIZED (SELECT * FROM seed WHERE beam > 4),
             bins AS (SELECT bank, sum(beam) AS power FROM shelf GROUP BY bank)
        SELECT b.bank, b.power, v.offsets FROM bins b CROSS JOIN LATERAL (
            WITH seed AS (SELECT beam FROM probes WHERE bank = b.bank)
            SELECT count(*) AS offsets FROM seed WHERE beam < 9
        ) v $q$, 'shelf'),
    ('shared', $q$
        WITH sample AS (SELECT bank, beam FROM probes FOR SHARE),
             bins AS (SELECT bank, sum(beam) AS power FROM sample GROUP BY bank)
        SELECT bank, power, (SELECT count(*) FROM sample) AS pulses FROM bins $q$, 'sample'),
    ('locked', $q$
        WITH locked AS (SELECT bank FROM probes WHERE seq < 8 FOR UPDATE),
             counts AS (SELECT bank, count(*) AS pulses FROM locked GROUP BY bank)
        SELECT * FROM counts $q$, 'locked'),
    ('volatile', $q$
        WITH ticks AS (SELECT seq, nextval('tick') AS n FROM probes WHERE seq <= 8 ORDER BY seq),
             tally AS (SELECT sum(n) AS power FROM ticks)
        SELECT power, (SELECT sum(n) FROM ticks) AS repeated FROM tally $q$, 'ticks');

CREATE TEMP SEQUENCE tick;
DO $$
DECLARE
    t trials;
    baseline jsonb;
    candidate jsonb;
    memory boolean := current_setting('server_version_num')::int >= 170000;
    explain_cmd text := 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON' ||
                        CASE WHEN memory THEN ', MEMORY' ELSE '' END || ') ';
BEGIN
    FOR t IN SELECT * FROM trials ORDER BY scenario LOOP
        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_col_scan = off;
        SET LOCAL sift.enable_scan = off;
        EXECUTE explain_cmd || t.stmt INTO baseline;
        ALTER SEQUENCE tick RESTART;
        EXECUTE 'CREATE TEMP TABLE wanted AS ' || t.stmt;

        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_col_scan = on;
        SET LOCAL sift.enable_scan = on;
        EXECUTE explain_cmd || t.stmt INTO candidate;
        ALTER SEQUENCE tick RESTART;
        EXECUTE 'CREATE TEMP TABLE actual AS ' || t.stmt;
        IF NOT EXISTS (TABLE wanted) OR EXISTS (
            (TABLE wanted EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE wanted)
        ) THEN
            RAISE EXCEPTION '% results differ', t.scenario;
        END IF;
        IF t.retained IS NOT NULL AND NOT jsonb_path_query_array(candidate, 'strict $.**."CTE Name"') @> to_jsonb(t.retained) THEN
            RAISE EXCEPTION '% lost its CTE boundary', t.scenario;
        END IF;
        IF t.retained IS NULL AND NOT jsonb_path_query_array(candidate, 'strict $.**."Custom Plan Provider"') @> '"Sift Aggregate"' THEN
            RAISE EXCEPTION '% lost accelerated aggregation', t.scenario;
        END IF;
        IF memory AND t.scenario = 'deep' THEN
            IF (candidate #>> '{0,Planning,Memory Used}') IS NULL OR
               (baseline #>> '{0,Planning,Memory Used}') IS NULL OR
               (candidate #>> '{0,Planning,Memory Used}')::int * 2 > (baseline #>> '{0,Planning,Memory Used}')::int * 3 THEN
                RAISE EXCEPTION 'single-reader planning exceeds 1.5 times native memory';
            END IF;
        END IF;
        DROP TABLE actual, wanted;
    END LOOP;
END $$;

SET plan_cache_mode = force_generic_plan;
PREPARE waves(int) AS
    WITH picked AS (SELECT bank, beam FROM probes WHERE bank = $1),
         bins AS (SELECT bank, count(*) AS pulses, sum(beam) AS power FROM picked GROUP BY bank)
    SELECT * FROM bins;
EXECUTE waves(1);
EXECUTE waves(2);
EXECUTE waves(1);
DEALLOCATE waves;
RESET plan_cache_mode;

DROP TABLE trials, probes;
DROP SEQUENCE tick;
DROP FUNCTION pg_temp.wave(int);
RESET sift.async_maintenance;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET jit;
RESET timezone;
