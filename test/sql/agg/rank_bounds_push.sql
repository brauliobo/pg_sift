-- Bounded outer key-relation membership pushdown into grouped window (row_number Top-K)
-- queries on partition keys common to every window, retaining the original join for fanout,
-- and preserving LEFT JOIN, global/mixed windows, LIMIT, NULLs, and excluded-partition errors.
SET client_min_messages = error;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET client_min_messages = warning;
SET work_mem = '32MB';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.async_maintenance = off;

CREATE TEMP TABLE pulses(seq int PRIMARY KEY, bank int, lane int NOT NULL, volts int);
CREATE TEMP TABLE pins(bank int, circuit int);
INSERT INTO pulses
-- 65,536 rows span 8 granules (8,192 rows/granule) so granule-level pruning (1 vs 8) is observable.
SELECT i, CASE WHEN i <> 65535 THEN i % 512 END, i / 512 % 8, i % 41 FROM generate_series(0, 65535) i;
INSERT INTO pins SELECT i, i / 4 FROM generate_series(0, 511) i;
INSERT INTO pins VALUES (1, 0), (NULL, 0), (1024, 0);

CREATE INDEX pulse_col ON pulses USING sift_col(seq, bank, lane, volts)
WITH (key_order = 'bank', preagg = 'off');
VACUUM (FREEZE, ANALYZE) pulses, pins;

CREATE TEMP TABLE work (
    layout text, label text, pushed bool, providers int, groups int, scanned int, stored int,
    result_rows int, matches bool
);

CREATE FUNCTION pg_temp.rank_probe(
    layout text, label text, partition_keys text, extra text DEFAULT '', cutoff text DEFAULT '',
    circuit int DEFAULT 0, consumer text DEFAULT 'inner', safe bool DEFAULT true
) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    q text;
    body text;
    j jsonb;
    node jsonb;
    n int;
    pred text := format('bank IN (SELECT bank FROM pins WHERE circuit = %s)', circuit);
    rewritten bool;
BEGIN
    FOREACH rewritten IN ARRAY ARRAY[false, true] LOOP
        IF rewritten AND NOT safe THEN EXIT; END IF;
        body := format('SELECT bank, lane, sum(volts) AS total,
                row_number() OVER (%s ORDER BY sum(volts) DESC, lane, bank) AS pos %s
                FROM pulses %s GROUP BY bank, lane %s', partition_keys, extra,
                CASE WHEN rewritten THEN 'WHERE bank = ANY(ARRAY(SELECT bank FROM pins WHERE circuit = ' || circuit || '))' ELSE '' END, cutoff);
        q := format('SELECT r.* FROM (%s) r %s AND r.pos <= 2', body,
            CASE consumer
                WHEN 'inner' THEN 'JOIN pins p ON r.bank = p.bank WHERE p.circuit = ' || circuit
                WHEN 'semi' THEN 'WHERE ' || pred
                WHEN 'exists' THEN 'WHERE EXISTS (SELECT FROM pins p WHERE p.bank = r.bank AND p.circuit = ' || circuit || ')'
                WHEN 'array' THEN 'WHERE bank = ANY(ARRAY(SELECT bank FROM pins WHERE circuit = ' || circuit || '))'
                WHEN 'left' THEN 'LEFT JOIN pins p ON r.bank = p.bank AND p.circuit = ' || circuit || ' WHERE TRUE'
                WHEN 'literal' THEN 'WHERE r.bank IN (0, 1, 2, 3)'
            END);
        IF NOT rewritten THEN
            SET LOCAL sift.enable_agg = off;
            SET LOCAL sift.enable_scan = off;
            SET LOCAL sift.enable_col_scan = off;
            EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE wanted AS ' || q INTO j;
            IF jsonb_path_exists(j, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift" || @."Index Name" == "pulse_col")') THEN
                RAISE EXCEPTION 'Expected native reference';
            END IF;
            SET LOCAL sift.enable_agg = on;
            SET LOCAL sift.enable_scan = on;
            SET LOCAL sift.enable_col_scan = on;
        END IF;
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE actual AS ' || q INTO j;
        SELECT count(*), jsonb_agg(x)->0 INTO n, node
        FROM jsonb_path_query(j, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift .*Aggregate$" && @."Actual Loops" > 0)') x;
        INSERT INTO work SELECT layout, label, rewritten, n, (node->>'Actual Rows')::numeric::int,
            coalesce((node#>>'{Sift,Granules,Scanned}')::int, 0),
            coalesce((node#>>'{Sift,Granules,Answered From Stored Aggregates}')::int, 0),
            count(*),
            NOT EXISTS ((TABLE wanted EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE wanted))
        FROM actual;
        DROP TABLE actual;
    END LOOP;
    DROP TABLE wanted;
END $$;

CREATE FUNCTION pg_temp.run_layout(layout text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    k text := 'PARTITION BY bank';
BEGIN
    PERFORM pg_temp.rank_probe(layout, 'inner', k);
    PERFORM pg_temp.rank_probe(layout, 'edges', k, '', '', 127);
    PERFORM pg_temp.rank_probe(layout, 'empty', k, '', '', 200);
    PERFORM pg_temp.rank_probe(layout, 'semi', k, '', '', 0, 'semi');
    PERFORM pg_temp.rank_probe(layout, 'exists', k, '', '', 0, 'exists');
    PERFORM pg_temp.rank_probe(layout, 'array', k, '', '', 0, 'array', false);
    PERFORM pg_temp.rank_probe(layout, 'literal', k, '', '', 0, 'literal', false);
    PERFORM pg_temp.rank_probe(layout, 'multi', k, ', count(*) OVER(PARTITION BY bank) cnt');
    PERFORM pg_temp.rank_probe(layout, 'mixed', k, ', count(*) OVER(PARTITION BY lane) cnt', '', 0, 'inner', false);
    PERFORM pg_temp.rank_probe(layout, 'global', '', ', count(*) OVER() cnt', '', 0, 'inner', false);
    PERFORM pg_temp.rank_probe(layout, 'left', k, '', '', 0, 'left', false);
    PERFORM pg_temp.rank_probe(layout, 'limit', k, '', 'ORDER BY bank DESC, lane LIMIT 24', 0, 'inner', false);
END $$;

-- 1) Raw columnar layout (no derived sift_preagg)
SELECT pg_temp.run_layout('raw');

-- 2) Derived granule-level sift_preagg layout
CREATE INDEX pulse_totals ON pulses USING sift_preagg (bank, lane) INCLUDE (volts)
WITH (base = 'pulse_col', measures = 'sum(volts), count(*)', granularity = 'granule');
SELECT pg_temp.run_layout('preagg');

-- 3) Observable SQLSTATE 22012 on excluded partitions must never be suppressed
-- (in aggregate argument, HAVING, and inner WHERE).
DO $$
DECLARE
    mode text;
    q text;
BEGIN
    FOREACH q IN ARRAY ARRAY[
        'SELECT r.* FROM (
            SELECT bank, lane, sum(volts / (bank - 9)) AS total,
                   row_number() OVER (PARTITION BY bank ORDER BY sum(volts / (bank - 9)), lane) AS pos
            FROM pulses GROUP BY bank, lane
        ) r JOIN pins p ON r.bank = p.bank WHERE p.circuit = 0 AND pos <= 2',
        'SELECT r.* FROM (
            SELECT bank, lane, sum(volts) AS total,
                   row_number() OVER (PARTITION BY bank ORDER BY sum(volts) DESC, lane) AS pos
            FROM pulses GROUP BY bank, lane HAVING sum(volts) / (bank - 9) >= 0
        ) r JOIN pins p ON r.bank = p.bank WHERE p.circuit = 0 AND pos <= 2',
        'SELECT r.* FROM (
            SELECT bank, lane, sum(volts) AS total,
                   row_number() OVER (PARTITION BY bank ORDER BY sum(volts) DESC, lane) AS pos
            FROM pulses WHERE volts / (bank - 9) >= 0 GROUP BY bank, lane
        ) r JOIN pins p ON r.bank = p.bank WHERE p.circuit = 0 AND pos <= 2'
    ] LOOP
        FOREACH mode IN ARRAY ARRAY['off', 'on'] LOOP
            PERFORM set_config('sift.enable_agg', mode, true);
            PERFORM set_config('sift.enable_scan', mode, true);
            PERFORM set_config('sift.enable_col_scan', mode, true);
            BEGIN
                EXECUTE q;
                RAISE EXCEPTION 'Unexpected suppression of division by zero, mode %', mode;
            EXCEPTION WHEN division_by_zero THEN
                NULL;
            END;
        END LOOP;
    END LOOP;
END $$;

-- Deterministic work-bound summary across both layouts
SELECT layout, label, pushed, providers, groups, scanned, stored, result_rows, matches
FROM work
ORDER BY layout, label, pushed;

-- Strict parity and work-bound assertions
DO $$
DECLARE
    failures text;
BEGIN
    IF (SELECT count(*) FROM work) <> 36 OR EXISTS (
        SELECT FROM work WHERE NOT matches
            OR providers <> 1 OR groups IS NULL
            OR (result_rows > 0 AND scanned + stored < 1)
            OR (label IN ('inner', 'multi', 'mixed') AND result_rows <> 10)
            OR (label IN ('semi', 'exists', 'edges', 'array', 'literal') AND result_rows <> 8)
            OR (label IN ('global', 'limit', 'empty') AND result_rows <> 0)
            OR (label = 'left' AND result_rows <> 1027)
            OR ((pushed OR label IN ('array', 'literal')) AND
                CASE WHEN label = 'empty' THEN groups <> 0 OR scanned + stored <> 0
                     ELSE groups <> 32 OR scanned + stored <> 1
                          OR (layout = 'preagg' AND stored <> 1) END)
    ) THEN
        RAISE EXCEPTION 'Check native parity, partition isolation, active aggregate, fanout and direct controls';
    END IF;
    SELECT string_agg(a.layout || ':' || a.label, ', ' ORDER BY a.layout, a.label) INTO failures
    FROM work a JOIN work b USING (layout, label)
    WHERE NOT a.pushed AND b.pushed
      AND (a.groups > b.groups OR a.scanned + a.stored > b.scanned + b.stored OR a.scanned > b.scanned);
    IF failures IS NOT NULL THEN
        RAISE EXCEPTION 'Bound complete window partitions before grouping for %', failures;
    END IF;
END $$;

DROP FUNCTION pg_temp.run_layout(text);
DROP FUNCTION pg_temp.rank_probe(text, text, text, text, text, int, text, bool);
DROP TABLE work, pulses, pins;
RESET sift.async_maintenance;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET work_mem;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
