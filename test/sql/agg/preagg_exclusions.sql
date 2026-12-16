-- Safe stored sift_preagg qualification for NOT IN (...) / <> ALL (...) exclusion predicates
-- across scalar and map aggregations, including strict 3-valued logic (empty array includes NULLs,
-- NULL list elements return 0 rows, bounded list size, and NULL-only / nullable map inputs).
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif

CREATE TEMP TABLE pulses (
    seq int PRIMARY KEY,
    board int,
    bank int,
    amps int,
    signs jsonb
);

INSERT INTO pulses
SELECT i,
       CASE WHEN i % 8191 <> 3 THEN i / 32 END,
       i / 4096,
       hashint4(i),
       CASE WHEN i % 1021 = 0 THEN NULL ELSE jsonb_build_object('v1', i % 31, 'v2', i % 23) END
FROM generate_series(0, 65535) i; -- 65536 rows span 16 granules so stored vs raw exclusion qualification and buffer access parity are exercised across multiple granules.

VACUUM (FREEZE, ANALYZE) pulses;

CREATE TEMP TABLE null_pulses (
    seq int PRIMARY KEY,
    board int,
    bank int,
    amps int,
    signs jsonb
);

INSERT INTO null_pulses
SELECT i,
       NULL::int,
       i % 4,
       i % 17,
       CASE WHEN i % 3 = 0 THEN NULL WHEN i % 3 = 1 THEN '{}'::jsonb ELSE jsonb_build_object('k1', i % 5) END
FROM generate_series(0, 511) i;

VACUUM (FREEZE, ANALYZE) null_pulses;

BEGIN;
SET LOCAL client_min_messages = warning;
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL max_parallel_maintenance_workers = 0;
SET LOCAL sift.async_maintenance = off;
SET LOCAL work_mem = '32MB';
SET LOCAL jit = off;

CREATE INDEX pulse_col ON pulses USING sift_col (seq, board, bank, amps, signs)
    WITH (key_order = 'board', paths = 'signs.* float8', preagg = 'off');
CREATE INDEX pulse_agg ON pulses USING sift_preagg (board, bank) INCLUDE (amps)
    WITH (base = 'pulse_col', measures = 'sum(amps),count(*)', granularity = 'granule');
CREATE INDEX pulse_map ON pulses USING sift_preagg (board, bank)
    WITH (base = 'pulse_col', unnest = 'signs.*', measures = 'sum(value),count(*)', granularity = 'granule');

CREATE INDEX null_pulse_col ON null_pulses USING sift_col (seq, board, bank, amps, signs)
    WITH (key_order = 'board', paths = 'signs.* float8', preagg = 'off');
CREATE INDEX null_pulse_agg ON null_pulses USING sift_preagg (board, bank) INCLUDE (amps)
    WITH (base = 'null_pulse_col', measures = 'sum(amps),count(*)', granularity = 'granule');
CREATE INDEX null_pulse_map ON null_pulses USING sift_preagg (board, bank)
    WITH (base = 'null_pulse_col', unnest = 'signs.*', measures = 'sum(value),count(*)', granularity = 'granule');

CREATE TEMP TABLE results (
    label text,
    mode text,
    hits int,
    reads int,
    raw int,
    stored int,
    n int,
    PRIMARY KEY (label, mode)
);

CREATE FUNCTION pg_temp.probe(tag text, original text, control text DEFAULT NULL)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    m text;
    q text;
    cfg text;
    j jsonb;
    a jsonb;
BEGIN
    FOREACH m IN ARRAY ARRAY['native', 'original', 'control'] LOOP
        CONTINUE WHEN m = 'control' AND control IS NULL;
        q := CASE WHEN m = 'control' THEN control ELSE original END;
        cfg := CASE WHEN m = 'native' THEN 'off' ELSE 'on' END;
        PERFORM set_config('sift.enable_agg', cfg, true),
                set_config('sift.enable_scan', cfg, true),
                set_config('sift.enable_col_scan', cfg, true);
        IF m = 'native' THEN
            EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;
            CONTINUE;
        END IF;
        EXECUTE 'CREATE TEMP TABLE got AS ' || q;
        IF EXISTS ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) THEN
            RAISE EXCEPTION 'Parity mismatch % %', tag, m;
        END IF;
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO j;
        a := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" == 1)');
        IF tag NOT LIKE '%nullable' AND tag NOT LIKE '%oversize' AND
           (a IS NULL OR jsonb_path_exists(j, 'strict $.** ? (@."Relation Name" == "pulses" && @."Actual Loops" > 0)')) THEN
            RAISE EXCEPTION 'Missing Sift Aggregate % %', tag, m;
        END IF;
        INSERT INTO results
        SELECT tag, m,
               coalesce((j#>>'{0,Plan,Shared Hit Blocks}')::int, 0) + coalesce((j#>>'{0,Plan,Local Hit Blocks}')::int, 0),
               coalesce((j#>>'{0,Plan,Shared Read Blocks}')::int, 0) + coalesce((j#>>'{0,Plan,Local Read Blocks}')::int, 0),
               coalesce((a#>>'{Sift,Granules,Scanned}')::int, 0),
               coalesce((a#>>'{Sift,Granules,Answered From Stored Aggregates}')::int, 0),
               count(*)
        FROM got;
        DROP TABLE got;
    END LOOP;
    DROP TABLE wanted;
END $$;

DO $$
DECLARE
    t record;
    q text;
    tag text;
    big_arr text;
BEGIN
    SELECT 'ARRAY[' || string_agg(i::text, ',') || ']::int[]'
    INTO big_arr
    FROM generate_series(1, 4100) i;

    FOR t IN SELECT * FROM (VALUES
        ('single',   'board <> 13',                NULL),
        ('sparse',   'board NOT IN (1,13,22)',     'board <> 1 AND board <> 13 AND board <> 22'),
        ('repeat',   'board <> ALL(ARRAY[1,13,13])', 'board <> 1 AND board <> 13'),
        ('narrow',   'bank NOT IN (1,6)',          'bank <> 1 AND bank <> 6'),
        ('empty',    'board <> ALL(ARRAY[]::int[])', 'TRUE'),
        ('nullable', 'board NOT IN (1,NULL,13)',   NULL),
        ('oversize', 'board <> ALL(' || big_arr || ')', NULL)
    ) v(name, pred, alt) LOOP
        FOREACH tag IN ARRAY ARRAY['scalar', 'map'] LOOP
            q := CASE WHEN tag = 'scalar'
                      THEN 'SELECT bank, count(*), sum(amps) FROM pulses WHERE %s GROUP BY 1'
                      ELSE 'SELECT k, count(*), sum(v::float8) FROM pulses CROSS JOIN LATERAL jsonb_each(signs) e(k,v) WHERE %s GROUP BY 1' END;
            PERFORM pg_temp.probe(tag || '_' || t.name, format(q, t.pred),
                                  CASE WHEN t.alt IS NOT NULL THEN format(q, t.alt) END);
        END LOOP;
    END LOOP;

    -- NULL-only input table: empty <> ALL must retain all NULL rows; non-empty / NULL-element must return 0 rows.
    PERFORM set_config('enable_seqscan', 'off', true);
    FOR t IN SELECT * FROM (VALUES
        ('null_only_sparse',   'board NOT IN (1,13)'),
        ('null_only_empty',    'board <> ALL(ARRAY[]::int[])'),
        ('null_only_nullable', 'board NOT IN (1,NULL,13)')
    ) v(name, pred) LOOP
        FOREACH tag IN ARRAY ARRAY['scalar', 'map'] LOOP
            q := CASE WHEN tag = 'scalar'
                      THEN 'SELECT bank, count(*), sum(amps) FROM null_pulses WHERE %s GROUP BY 1'
                      ELSE 'SELECT k, count(*), sum(v::float8) FROM null_pulses CROSS JOIN LATERAL jsonb_each(signs) e(k,v) WHERE %s GROUP BY 1' END;
            PERFORM pg_temp.probe(tag || '_' || t.name, format(q, t.pred), NULL);
        END LOOP;
    END LOOP;
END $$;

SELECT label, mode, raw > 0 AS used_raw, stored > 0 AS used_stored, n > 0 AS has_rows
FROM results
ORDER BY label, mode;

SELECT count(*) AS excess_work
FROM results a
JOIN results b USING (label)
WHERE a.mode = 'original' AND b.mode = 'control'
  AND (a.raw > b.raw OR a.stored = 0 OR a.hits + a.reads > 2 * (b.hits + b.reads) + 8);

ROLLBACK;

DROP TABLE pulses, null_pulses;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
