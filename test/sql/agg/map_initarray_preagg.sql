-- Safe runtime PARAM_EXEC array evaluation in map sift_preagg binding:
-- Verifies generic prepared execution of board = ANY(ARRAY(SELECT board FROM pins))
-- answers from stored granule preaggregates (raw = 0, stored = control) across changing
-- key sets (spread, nulls, empty, dense, dup, edges, again), combined ext->where + vqual,
-- correlated LATERAL rescans, oversized-array bounded fallback, and 22012 error parity.
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET work_mem = '32MB';
SET jit = off;

CREATE TEMP TABLE pulses(seq int PRIMARY KEY, board int, bank int, amps int, signs jsonb);
INSERT INTO pulses
SELECT i, CASE WHEN i % 8191 <> 3 THEN i / 32 END, i / 4096, hashint4(i),
       jsonb_build_object('v1', i % 31, 'v2', i % 23)
FROM generate_series(0, 32767) i;
VACUUM (FREEZE, ANALYZE) pulses;

CREATE INDEX pulse_col ON pulses USING sift_col(seq, board, bank, amps, signs)
WITH (key_order = 'board', paths = 'signs.* float8', preagg = 'off');
CREATE INDEX pulse_map ON pulses USING sift_preagg(board, bank)
WITH (base = 'pulse_col', unnest = 'signs.*', measures = 'sum(value),count(*)', granularity = 'granule');
ANALYZE pulses;

CREATE TEMP TABLE results(
    label text, mode text, raw int, stored int, n int,
    PRIMARY KEY (label, mode)
);
CREATE TEMP TABLE pins(board int);

SET plan_cache_mode = force_generic_plan;
PREPARE pull AS
SELECT k, count(*), sum(v::float8)
FROM pulses CROSS JOIN LATERAL jsonb_each(signs) e(k, v)
WHERE board = ANY(ARRAY(SELECT board FROM pins))
GROUP BY 1;

DO $$
DECLARE
    t record;
    m text;
    q text;
    cfg text;
    j jsonb;
    a jsonb;
BEGIN
    FOR t IN SELECT * FROM (VALUES
        ('spread', ARRAY(SELECT generate_series(0, 1023, 16))),
        ('nulls',  ARRAY[NULL, NULL]::int[]),
        ('empty',  ARRAY[]::int[]),
        ('dense',  ARRAY(SELECT generate_series(0, 1023, 4))),
        ('dup',    ARRAY(SELECT generate_series(0, 1023, 32)) || ARRAY[0, 0, NULL]),
        ('edges',  ARRAY[1, 1023]),
        ('again',  ARRAY(SELECT generate_series(0, 1023, 16)))
    ) v(name, keys) LOOP
        DELETE FROM pins;
        INSERT INTO pins SELECT unnest(t.keys);
        FOREACH m IN ARRAY ARRAY['native', 'original', 'control'] LOOP
            cfg := CASE WHEN m = 'native' THEN 'off' ELSE 'on' END;
            PERFORM set_config('sift.enable_agg', cfg, true),
                    set_config('sift.enable_scan', cfg, true),
                    set_config('sift.enable_col_scan', cfg, true);
            IF m = 'native' THEN
                EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE wanted AS
                         SELECT k, count(*), sum(v::float8) FROM pulses
                         CROSS JOIN LATERAL jsonb_each(signs) e(k, v)
                         WHERE board = ANY(ARRAY(SELECT board FROM pins)) GROUP BY 1' INTO j;
                IF jsonb_path_exists(j, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name" == "pulse_col")') THEN
                    RAISE EXCEPTION 'Expected native reference %', t.name;
                END IF;
                CONTINUE;
            END IF;
            q := CASE WHEN m = 'original' THEN 'EXECUTE pull'
                 ELSE 'SELECT k, count(*), sum(v::float8) FROM pulses
                       CROSS JOIN LATERAL jsonb_each(signs) e(k, v)
                       WHERE board IN (SELECT board FROM pins) GROUP BY 1' END;
            EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got AS ' || q INTO j;
            IF EXISTS ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) THEN
                RAISE EXCEPTION 'Parity mismatch % %', t.name, m;
            END IF;
            a := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" == 1)');
            IF a IS NULL OR jsonb_path_exists(j, 'strict $.** ? (@."Relation Name" == "pulses" && @."Actual Loops" > 0)') THEN
                RAISE EXCEPTION 'Missing aggregate % %', t.name, m;
            END IF;
            INSERT INTO results
            SELECT t.name, m,
                   coalesce((a #>> '{Sift,Granules,Scanned}')::int, 0),
                   coalesce((a #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0),
                   count(*)
            FROM got;
            DROP TABLE got;
        END LOOP;
        DROP TABLE wanted;
    END LOOP;

    IF (SELECT generic_plans FROM pg_prepared_statements WHERE name = 'pull') <> 7 THEN
        RAISE EXCEPTION 'Expected 7 generic plan executions';
    END IF;

    -- Combined ext->where (bank = 0) + vqual PARAM_EXEC array must also use stored preagg.
    DELETE FROM pins;
    INSERT INTO pins VALUES (1), (1023);
    PERFORM set_config('sift.enable_agg', 'off', true),
            set_config('sift.enable_scan', 'off', true),
            set_config('sift.enable_col_scan', 'off', true);
    CREATE TEMP TABLE wanted AS
    SELECT k, count(*), sum(v::float8) FROM pulses CROSS JOIN LATERAL jsonb_each(signs) e(k, v)
    WHERE bank = 0 AND board = ANY(ARRAY(SELECT board FROM pins)) GROUP BY 1;
    PERFORM set_config('sift.enable_agg', 'on', true),
            set_config('sift.enable_scan', 'on', true),
            set_config('sift.enable_col_scan', 'on', true);
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got AS
             SELECT k, count(*), sum(v::float8) FROM pulses CROSS JOIN LATERAL jsonb_each(signs) e(k, v)
             WHERE bank = 0 AND board = ANY(ARRAY(SELECT board FROM pins)) GROUP BY 1' INTO j;
    IF EXISTS ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) THEN
        RAISE EXCEPTION 'Combined predicate parity mismatch';
    END IF;
    a := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" == 1)');
    IF a IS NULL OR coalesce((a #>> '{Sift,Granules,Scanned}')::int, 0) <> 0 OR
       coalesce((a #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0) < 1 THEN
        RAISE EXCEPTION 'Expected 0 raw / >=1 stored for combined bank + array predicate';
    END IF;
    DROP TABLE got, wanted;

    -- Oversized array (> SIFT_POINT_MAX_VALUES) must bound copying and fall back cleanly with exact parity.
    DELETE FROM pins;
    INSERT INTO pins SELECT g % 1024 FROM generate_series(1, 5000) g;
    PERFORM set_config('sift.enable_agg', 'off', true),
            set_config('sift.enable_scan', 'off', true),
            set_config('sift.enable_col_scan', 'off', true);
    CREATE TEMP TABLE wanted AS
    SELECT k, count(*), sum(v::float8) FROM pulses CROSS JOIN LATERAL jsonb_each(signs) e(k, v)
    WHERE board = ANY(ARRAY(SELECT board FROM pins)) GROUP BY 1;
    PERFORM set_config('sift.enable_agg', 'on', true),
            set_config('sift.enable_scan', 'on', true),
            set_config('sift.enable_col_scan', 'on', true);
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got AS EXECUTE pull' INTO j;
    IF EXISTS ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) THEN
        RAISE EXCEPTION 'Oversized array parity mismatch';
    END IF;
    a := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" == 1)');
    IF a IS NULL OR coalesce((a #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0) <> 0 THEN
        RAISE EXCEPTION 'Expected bounded fallback for oversized array';
    END IF;
    DROP TABLE got, wanted;

    -- Raising InitPlan (22012) must remain observable with Sift Aggregate enabled or disabled.
    DELETE FROM pins;
    INSERT INTO pins VALUES (0);
    FOREACH m IN ARRAY ARRAY['on', 'off'] LOOP
        PERFORM set_config('sift.enable_agg', m, true);
        BEGIN
            EXECUTE 'SELECT k, count(*), sum(v::float8) FROM pulses CROSS JOIN LATERAL jsonb_each(signs) e(k, v)
                     WHERE board = ANY(ARRAY(SELECT 1 / board FROM pins)) GROUP BY 1';
            RAISE EXCEPTION 'Lost array error for %', m;
        EXCEPTION WHEN division_by_zero THEN NULL;
        END;
    END LOOP;
END $$;

SELECT label, mode, raw, stored, n
FROM results
ORDER BY label, mode;

SELECT count(*) AS excess_raw
FROM results a JOIN results b USING (label)
WHERE a.mode = 'original' AND b.mode = 'control' AND (a.raw > b.raw OR a.stored <> b.stored);

-- Correlated LATERAL rescan across changing array PARAM_EXEC values must not reuse stale keys.
SELECT t.tag, s.k, s.cnt, s.tot
FROM (VALUES
    ('edges', ARRAY[1, 1023]),
    ('empty', ARRAY[]::int[]),
    ('nulls', ARRAY[NULL::int]),
    ('dup',   ARRAY[0, 0, NULL])
) AS t(tag, keys)
CROSS JOIN LATERAL (
    SELECT k, count(*) AS cnt, sum(v::float8) AS tot
    FROM pulses CROSS JOIN LATERAL jsonb_each(signs) e(k, v)
    WHERE board = ANY(t.keys)
    GROUP BY 1
) s
ORDER BY t.tag, s.k;

DEALLOCATE pull;
DROP TABLE results, pins, pulses;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET plan_cache_mode;
RESET jit;
RESET work_mem;
RESET sift.async_maintenance;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;
