SET client_min_messages = error;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET hash_mem_multiplier = 2;

CREATE TEMP TABLE packets (seq int, bank int, port int, pin int, ticks int);
INSERT INTO packets
SELECT i, b, CASE WHEN i % 7 = 0 THEN i % 16 ELSE 0 END, CASE WHEN i % 3 <> 0 THEN i % 4 END, i % 32
FROM generate_series(1,8192) i CROSS JOIN generate_series(0,1) b
WHERE b = 0 OR i % 2 = 0;
CREATE INDEX packets_col ON packets USING sift_col (seq, bank, port, pin, ticks) WITH (preagg = 'off');
VACUUM (FREEZE, ANALYZE) packets;

CREATE FUNCTION pg_temp.run_packet_rollup(parts int, exact_ids boolean, allowance text)
RETURNS TABLE (layers int, cells bigint, writes bigint, reads bigint, spills bigint, bytes bigint, peak bigint, budget bigint)
LANGUAGE plpgsql AS $$
DECLARE
    q text := $q$
WITH readings AS (
    SELECT seq, bank, port, pin, avg(ticks::float8) AS amp FROM packets GROUP BY 1,2,3,4
    UNION ALL
    SELECT seq, bank, port, NULL::int, avg(ticks::float8) FROM packets GROUP BY 1,2,3
)
SELECT bank, port, pin, count(*) AS cells, count(DISTINCT seq) AS pulses,
       count(DISTINCT seq) FILTER (WHERE amp < 8) AS lo,
       count(DISTINCT seq) FILTER (WHERE amp >= 8 AND amp < 24) AS mid,
       count(DISTINCT seq) FILTER (WHERE amp >= 24) AS hi
FROM readings GROUP BY GROUPING SETS ((bank,port,pin), (bank,pin)%s)
$q$;
    j jsonb;
    n jsonb;
    m jsonb;
BEGIN
    q := format(q, CASE WHEN parts = 4 THEN ', (port,pin), (pin)' ELSE '' END);
    IF NOT exact_ids THEN
        q := replace(q, 'DISTINCT seq', 'seq');
    END IF;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL work_mem = '16MB';
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE reference AS ' || q INTO j;
    IF jsonb_path_exists(j, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift")') THEN
        RAISE EXCEPTION 'unexpected accelerated reference';
    END IF;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    PERFORM set_config('work_mem', allowance, true);
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, BUFFERS, FORMAT JSON) CREATE TEMP TABLE actual AS ' || q INTO j;
    n := j #> '{0,Plan}';
    IF n->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Two-Level Aggregate'
        OR (n->>'Actual Loops')::int IS DISTINCT FROM 1
        OR jsonb_array_length(n->'Grouping Sets') IS DISTINCT FROM parts THEN
        RAISE EXCEPTION 'expected a two-level fold with % grouping sets', parts;
    END IF;
    IF NOT EXISTS (TABLE reference) OR EXISTS (
        (TABLE actual EXCEPT ALL TABLE reference) UNION ALL (TABLE reference EXCEPT ALL TABLE actual)
    ) THEN
        RAISE EXCEPTION 'packet counts differ at % with % grouping sets', allowance, parts;
    END IF;
    IF exact_ids AND NOT EXISTS (
        SELECT FROM actual a WHERE bank = 0 AND port IS NULL AND pin IS NULL
          AND a.cells > pulses AND pulses = 8192 AND lo + mid + hi = pulses
    ) THEN
        RAISE EXCEPTION 'check distinct pulses across colliding null pins and slots';
    END IF;
    DROP TABLE actual, reference;
    m := n #> '{Sift,I/O and Memory}';
    layers := (n->>'Input Aggregate Count')::int;
    cells := (n->>'Intermediate Groups')::bigint;
    writes := (n->>'Temp Written Blocks')::bigint;
    reads := (n->>'Temp Read Blocks')::bigint;
    spills := (m->>'Spill Count')::bigint;
    bytes := (m->>'Spill Bytes')::bigint;
    peak := (m->>'Peak Memory')::bigint;
    budget := (m->>'Memory Budget')::bigint;
    IF reads IS NULL OR writes IS NULL OR layers IS DISTINCT FROM 2 OR cells IS DISTINCT FROM 24576 THEN
        RAISE EXCEPTION 'missing packet fold or block counters';
    END IF;
    IF (parts = 2 OR allowance = '16MB' OR NOT exact_ids) AND (writes <> 0 OR reads <> 0) THEN
        RAISE EXCEPTION 'unexpected temp activity with % sets at %', parts, allowance;
    END IF;
    IF exact_ids AND allowance = '2MB' AND (writes = 0 OR reads = 0) THEN
        RAISE EXCEPTION 'low-budget control did not exercise temp storage';
    END IF;
    RETURN NEXT;
END
$$;

CREATE TEMP TABLE runs AS
SELECT v.*, r.* FROM (VALUES
    (4, true, '16MB'), (4, true, '4MB'), (2, true, '4MB'),
    (4, true, '2MB'), (4, false, '2MB')
) v(parts, exact_ids, allowance)
CROSS JOIN LATERAL pg_temp.run_packet_rollup(parts, exact_ids, allowance) r;

SELECT count(*) AS verified_folds FROM runs;

\if :{?diagnostics}
TABLE runs ORDER BY parts, exact_ids, allowance COLLATE "C";
\endif
SELECT EXISTS (SELECT FROM runs WHERE (writes > 0 AND (spills > 0 AND bytes > 0) IS NOT TRUE)
                                   OR (peak > 0 AND budget > 0) IS NOT TRUE) AS gaps \gset
DROP TABLE runs, packets;
DROP FUNCTION pg_temp.run_packet_rollup(int, boolean, text);
RESET hash_mem_multiplier;
RESET sift.async_maintenance;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET jit;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
\if :{?strict}
\if :strict
\if :gaps
DO $$ BEGIN RAISE EXCEPTION 'Report two-level distinct memory and spills on the executing node'; END $$;
\endif
\endif
\endif
\unset gaps
