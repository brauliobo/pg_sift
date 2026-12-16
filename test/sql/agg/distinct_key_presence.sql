-- Per-group non-NULL presence optimization for GROUP BY key with COUNT(DISTINCT same_key).
-- Verifies zero temp spill at tight work_mem (256kB) for unfiltered, selective, empty,
-- sparse, HAVING, and shared-key GROUPING SETS queries, while preserving NULL keys,
-- rolled-up GROUPING SETS where the key is omitted, unrelated COUNT(DISTINCT measure),
-- guarded division, and exposed division-by-zero (22012).
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif

CREATE TEMP TABLE packets (
    seq int PRIMARY KEY,
    bank int,
    pin int,
    volts int
);

INSERT INTO packets
SELECT i,
       i % 8,
       i / 3,
       CASE WHEN i % 101 <> 0 THEN (i * 137) % 701 END
FROM generate_series(1, 32768) i;

CREATE INDEX packet_col ON packets USING sift_col (seq, bank, pin, volts) WITH (preagg = 'off');
VACUUM (FREEZE, ANALYZE) packets;

BEGIN;
SET LOCAL client_min_messages = warning;
SET LOCAL sift.async_maintenance = off;
SET LOCAL jit = off;
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL max_parallel_maintenance_workers = 0;
SET LOCAL hash_mem_multiplier = 2;

CREATE TEMP TABLE checks (
    ord int PRIMARY KEY,
    label text,
    kib int,
    rows_out int,
    zero_spill bool
);

CREATE FUNCTION pg_temp.measure(ord int, label text, kib int, q text)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    v text;
    setting text;
    j jsonb;
    p jsonb;
    s jsonb;
    io jsonb;
    spilled bigint;
BEGIN
    FOREACH v IN ARRAY ARRAY['native', 'sift'] LOOP
        setting := CASE WHEN v = 'native' THEN 'off' ELSE 'on' END;
        PERFORM set_config('work_mem', kib || 'kB', true),
                set_config('sift.enable_scan', setting, true),
                set_config('sift.enable_agg', setting, true),
                set_config('sift.enable_col_scan', setting, true);
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, TIMING OFF) ' || q INTO j;
        p := j #> '{0,Plan}';
        IF v = 'native' THEN
            IF jsonb_path_exists(p, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name" == "packet_col")') THEN
                RAISE EXCEPTION 'Reference was accelerated: %', label;
            END IF;
            EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;
            CONTINUE;
        END IF;
        EXECUTE 'CREATE TEMP TABLE got AS ' || q;
        IF EXISTS ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted))
            OR (SELECT count(*) FROM got) <> (p ->> 'Actual Rows')::numeric THEN
            RAISE EXCEPTION 'Changed results: %/%', label, kib;
        END IF;
        s := jsonb_path_query_first(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" == 1)');
        IF s IS NULL OR jsonb_path_exists(p, 'strict $.** ? (@."Relation Name" == "packets" && @."Actual Loops" > 0)') THEN
            RAISE EXCEPTION 'Missing active aggregate: %/%', label, kib;
        END IF;
        io := s #> '{Sift,I/O and Memory}';
        spilled := (p ->> 'Temp Read Blocks')::bigint
                 + (p ->> 'Temp Written Blocks')::bigint
                 + coalesce((io ->> 'Spill Bytes')::bigint, 0);
        INSERT INTO checks
        VALUES (ord, label, kib, (p ->> 'Actual Rows')::numeric::int, spilled = 0);
        DROP TABLE got;
    END LOOP;
    DROP TABLE wanted;
END $$;

DO $$
DECLARE
    q text := 'SELECT volts, %s AS n, sum(bank) AS signal FROM packets GROUP BY volts';
    mode text;
BEGIN
    PERFORM pg_temp.measure(1, 'key',      256,  format(q, 'count(DISTINCT volts)'));
    PERFORM pg_temp.measure(2, 'some',     256,  format(q, 'count(DISTINCT volts) FILTER (WHERE bank < 3)'));
    PERFORM pg_temp.measure(3, 'none',     256,  format(q, 'count(DISTINCT volts) FILTER (WHERE bank > 8)'));
    PERFORM pg_temp.measure(4, 'rare',     256,  format(q, 'count(DISTINCT volts) FILTER (WHERE pin < 10)'));
    PERFORM pg_temp.measure(5, 'key_only', 256,  'SELECT volts, count(DISTINCT volts) AS n FROM packets GROUP BY volts');
    PERFORM pg_temp.measure(6, 'having',   256,  'SELECT volts, sum(bank) AS signal FROM packets GROUP BY volts HAVING count(DISTINCT volts) FILTER (WHERE bank < 3) = 1');
    PERFORM pg_temp.measure(7, 'gset_all', 256,  'SELECT bank, volts % 4 AS bucket, count(DISTINCT bank) AS n, sum(pin) AS s FROM packets GROUP BY GROUPING SETS ((bank, volts % 4), (bank))');
    PERFORM pg_temp.measure(8, 'empty',    256,  'SELECT volts, count(DISTINCT volts) AS n FROM packets WHERE bank < 0 GROUP BY volts');
    PERFORM pg_temp.measure(9, 'key_2m',   2048, format(q, 'count(DISTINCT volts)'));
    PERFORM pg_temp.measure(10, 'other',   256,  format(q, 'count(DISTINCT bank)'));
    PERFORM pg_temp.measure(11, 'rollup',  2048, 'SELECT volts, count(DISTINCT volts), sum(bank) FROM packets GROUP BY GROUPING SETS ((volts), ())');
    PERFORM pg_temp.measure(12, 'guard',   2048, format(q, 'count(DISTINCT volts) FILTER (WHERE CASE WHEN pin <> 11 THEN 1 / (pin - 11) = 0 ELSE false END)'));
    FOREACH mode IN ARRAY ARRAY['off', 'on'] LOOP
        PERFORM set_config('sift.enable_agg', mode, true),
                set_config('sift.enable_scan', mode, true),
                set_config('sift.enable_col_scan', mode, true);
        BEGIN
            EXECUTE format(q, 'count(DISTINCT volts) FILTER (WHERE 1 / (pin - 11) = 0)');
            RAISE EXCEPTION 'Expected 22012 with %', mode;
        EXCEPTION WHEN division_by_zero THEN
            NULL;
        END;
    END LOOP;
END $$;

SELECT label, kib, rows_out, zero_spill FROM checks ORDER BY ord;

ROLLBACK;
DROP TABLE packets;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
