SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';
SET default_statistics_target = 300;

CREATE TEMP TABLE pulses (seq int PRIMARY KEY, port int NOT NULL, stamp date NOT NULL, volts int, payload jsonb);
INSERT INTO pulses
SELECT i, (i * 7919) % 1024 + 1, DATE '2008-01-01' + (i / 1024) * 3, i % 5,
       jsonb_build_object('am', i % 11, 'fm', i % 9)
FROM generate_series(0, 16383) i;
CREATE TEMP TABLE plain_pulses AS TABLE pulses;
CREATE INDEX pulse_col ON pulses USING sift_col (seq, port, stamp, volts, payload)
WITH (key_order = 'port,stamp', paths = 'payload.* float8', preagg = 'off');
VACUUM (FREEZE, ANALYZE) pulses, plain_pulses;

CREATE INDEX pulse_day ON pulses USING sift_preagg (port, stamp)
WITH (base = 'pulse_col', unnest = 'payload.*', granularity = 'granule',
      measures = 'avg(value), count(distinct seq), buckets(value, 3, 6), per_fact');
CREATE INDEX pulse_group ON pulses USING sift_preagg (port, stamp) INCLUDE (volts)
WITH (base = 'pulse_col', measures = 'sum(volts), count(*)', granularity = 'granule');

CREATE TEMP TABLE checks (
    shape text, mode text, bind text, delta int, rows_out int, accelerated bool, full_scan bool,
    raw int, stored int, max_work int,
    PRIMARY KEY (shape, mode, bind)
);

DO $$
DECLARE
    shape_name text;
    pred text;
    typ text;
    q text;
    m text;
    tag text;
    arg text;
    ceiling int;
    attempts int;
    j jsonb;
    node jsonb;
    state text;
    expected_state text;
    stmt text;
BEGIN
    FOR shape_name, typ, pred IN VALUES
        ('scalar', 'int', 'port = $1'),
        ('optional_scalar', 'int', '($1 IS NULL OR port = $1)'),
        ('array', 'int[]', 'port = ANY($1)'),
        ('window', 'int[], date, date', 'port = ANY($1) AND stamp BETWEEN $2 AND $3'),
        ('optional_array', 'int[]', '($1 IS NULL OR port = ANY($1))'),
        ('optional_plain', 'int[]', '($1 IS NULL OR port = ANY($1))'),
        ('residual', 'int[]', '(port = ANY($1) OR port = 1024)'),
        ('raise', 'int[]', '($1 IS NULL OR port = ANY($1) OR 1 / (port - port) > 0)')
    LOOP
        q := CASE WHEN shape_name = 'optional_plain' THEN
            'SELECT stamp, count(*), sum(volts) FROM %I WHERE %s GROUP BY 1'
        ELSE
            'SELECT key, count(DISTINCT seq), avg((value #>> ''{}'')::float8) FROM %I
             CROSS JOIN LATERAL jsonb_each(payload) s(key, value) WHERE %s GROUP BY 1'
        END;
        EXECUTE format('PREPARE filtered(%s) AS ', typ) || format(q, 'pulses', pred);
        EXECUTE format('PREPARE unindexed(%s) AS ', typ) || format(q, 'plain_pulses', pred);
        FOREACH m IN ARRAY ARRAY['force_generic_plan', 'force_custom_plan'] LOOP
            PERFORM set_config('plan_cache_mode', m, true);
            attempts := 0;
            FOR tag, arg, ceiling IN VALUES
                ('first', '{1}', 1), ('absent', '{1600}', 0), ('null', NULL, 0),
                ('empty', '{}', 0), ('dense', (SELECT array_agg(g)::text FROM generate_series(1, 1024) g), 4),
                ('empty_again', '{}', 0), ('null_only', '{NULL}', 0),
                ('mixed', '{4,NULL,4}', 1), ('ends', '{1,1024}', 2), ('last', '{1}', 1)
            LOOP
                IF typ = 'int' THEN
                    CONTINUE WHEN tag NOT IN ('first', 'absent', 'null', 'last');
                    arg := (arg::int[])[1]::text;
                END IF;
                CONTINUE WHEN shape_name IN ('residual', 'raise') AND tag NOT IN ('null', 'empty', 'mixed');
                CONTINUE WHEN m = 'force_custom_plan' AND tag NOT IN ('first', 'empty', 'null_only');
                IF shape_name IN ('residual', 'raise') OR (tag = 'null' AND shape_name LIKE 'optional%') THEN
                    ceiling := 4;
                END IF;
                arg := quote_nullable(arg);
                IF shape_name = 'window' THEN
                    arg := arg || ', DATE ''2008-01-01'', DATE ''2008-01-10''';
                END IF;
                expected_state := CASE WHEN shape_name = 'raise' AND tag <> 'null' THEN '22012' ELSE '00000' END;
                FOREACH stmt IN ARRAY ARRAY['unindexed', 'filtered'] LOOP
                    state := '00000';
                    BEGIN
                        EXECUTE format('EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON)
                            CREATE TEMP TABLE %I AS EXECUTE %I(%s)', stmt, stmt, arg) INTO j;
                    EXCEPTION WHEN division_by_zero THEN
                        state := SQLSTATE;
                    END;
                    IF state <> expected_state THEN
                        RAISE EXCEPTION '% % % %, got %, expected %', shape_name, m, tag, stmt, state, expected_state;
                    END IF;
                    IF stmt = 'unindexed' AND state = '00000' AND
                       jsonb_path_exists(j, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift")') THEN
                        RAISE EXCEPTION 'unexpected accelerated reference';
                    END IF;
                END LOOP;
                attempts := attempts + 1;
                CONTINUE WHEN state <> '00000';
                node := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" > 0)');
                INSERT INTO checks
                SELECT shape_name, substr(m, 7, 1), tag, count(*), (SELECT count(*) FROM filtered), node IS NOT NULL,
                       jsonb_path_exists(j, 'strict $.** ? (@."Relation Name" == "pulses" && @."Actual Loops" > 0 && @."Node Type" == "Seq Scan")'),
                       coalesce((node #>> '{Sift,Granules,Scanned}')::int, 0),
                       coalesce((node #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0), ceiling
                FROM ((TABLE filtered EXCEPT ALL TABLE unindexed) UNION ALL
                      (TABLE unindexed EXCEPT ALL TABLE filtered)) differences;
                DROP TABLE filtered, unindexed;
            END LOOP;
            IF NOT EXISTS (SELECT FROM pg_prepared_statements WHERE name = 'filtered' AND
                CASE WHEN m = 'force_generic_plan' THEN generic_plans = attempts AND custom_plans = 0
                     ELSE custom_plans = attempts END) THEN
                RAISE EXCEPTION 'wrong plan counts for % %', shape_name, m;
            END IF;
        END LOOP;
        DEALLOCATE filtered;
        DEALLOCATE unindexed;
    END LOOP;
END $$;

SELECT shape, count(*) AS cases, sum(delta) AS differences
FROM checks GROUP BY shape ORDER BY shape;

DO $$
BEGIN
    IF (SELECT count(*) FROM checks) <> 67 OR EXISTS (SELECT FROM checks WHERE delta <> 0 OR (max_work = 0 AND rows_out <> 0)
        OR (max_work > 0 AND rows_out = 0)
        OR (bind IN ('first', 'last', 'mixed', 'ends') AND shape <> 'residual'
            AND (NOT accelerated OR raw + stored = 0))
        OR (shape IN ('scalar', 'array', 'window') AND bind IN ('first', 'last')
            AND to_regclass('pg_temp.pulse_day') IS NOT NULL AND stored <> 1)
        OR (shape IN ('scalar', 'array', 'window') AND max_work > 0 AND raw + stored > max_work)) THEN
        RAISE EXCEPTION 'result or selective control failed';
    END IF;
    IF EXISTS (SELECT FROM checks WHERE shape IN ('scalar', 'array', 'window') AND
               (raw + stored > max_work OR full_scan)) THEN
        RAISE EXCEPTION 'mandatory bind exceeds work bound';
    END IF;
    IF EXISTS (SELECT FROM checks WHERE shape LIKE 'optional%' AND
        (raw + stored > max_work OR full_scan OR
         (bind IN ('first', 'last', 'mixed') AND to_regclass('pg_temp.pulse_day') IS NOT NULL AND stored <> 1))) THEN
        RAISE EXCEPTION 'optional bind exceeds work bound or misses stored reuse';
    END IF;
END $$;

DROP TABLE checks, pulses, plain_pulses;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET default_statistics_target;
RESET maintenance_work_mem;
RESET work_mem;
RESET sift.async_maintenance;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET jit;
RESET client_min_messages;
