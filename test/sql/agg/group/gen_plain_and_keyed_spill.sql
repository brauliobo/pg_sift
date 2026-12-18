-- Generic non-spillable aggregates at 64 kB work_mem: plain aggregates (nk = 0)
-- stay in memory with zero spills, while keyed and mixed-set aggregates freeze
-- and spill rows with exact native parity.
\set ON_ERROR_STOP on
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif

SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET hash_mem_multiplier = 1;
SET work_mem = '64kB';
SET statement_timeout = '30s';
SET enable_seqscan = off;

CREATE TABLE facts (id int, tenant_id int, value_num int) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT id, 1, id % 97 FROM generate_series(1, 24000) id;
ANALYZE facts;
UPDATE facts SET tenant_id = CASE WHEN id <= 5000 THEN id % 4093 ELSE 5000 END;
CREATE INDEX facts_col ON facts USING sift_col (id, tenant_id, value_num) WITH (preagg = 'off');
VACUUM (FREEZE) facts;

CREATE FUNCTION pg_temp.check_spill_case(label text, q text)
RETURNS TABLE (
    kind text,
    matching bool,
    pushed bool,
    strategy text,
    spilled bool,
    temp_written bool,
    granules_scanned int,
    row_count bigint
) LANGUAGE plpgsql AS $$
DECLARE
    doc jsonb;
    diff_rows bigint;
BEGIN
    SET LOCAL enable_seqscan = on;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE want AS ' || q;

    SET LOCAL enable_seqscan = off;
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO doc;
    EXECUTE 'CREATE TEMP TABLE got AS ' || q;

    SELECT count(*) INTO row_count FROM want;
    SELECT count(*) INTO diff_rows
    FROM ((TABLE got EXCEPT ALL TABLE want) UNION ALL (TABLE want EXCEPT ALL TABLE got)) d;
    DROP TABLE got, want;

    kind := label;
    matching := (diff_rows = 0);
    pushed := (doc #>> '{0,Plan,Custom Plan Provider}' = 'Sift Aggregate');
    strategy := doc #>> '{0,Plan,Strategy}';
    spilled := (coalesce((doc #>> '{0,Plan,Sift,I/O and Memory,Spill Count}')::bigint, 0) > 0);
    temp_written := (coalesce((doc #>> '{0,Plan,Temp Written Blocks}')::int, 0) > 0);
    granules_scanned := coalesce((doc #>> '{0,Plan,Sift,Granules,Scanned}')::int, 0);
    RETURN NEXT;
END $$;

WITH results AS (
    SELECT * FROM pg_temp.check_spill_case(
        'plain',
        'SELECT jsonb_array_length(jsonb_agg(value_num)) AS n FROM facts'
    )
    UNION ALL
    SELECT * FROM pg_temp.check_spill_case(
        'keyed',
        'SELECT tenant_id, jsonb_array_length(jsonb_agg(value_num)) AS n FROM facts GROUP BY tenant_id'
    )
    UNION ALL
    SELECT * FROM pg_temp.check_spill_case(
        'rollup',
        'SELECT tenant_id, grouping(tenant_id) AS g, jsonb_array_length(jsonb_agg(value_num)) AS n FROM facts GROUP BY ROLLUP(tenant_id)'
    )
)
SELECT kind,
       matching,
       pushed,
       strategy,
       spilled,
       temp_written,
       granules_scanned > 0
           AND granules_scanned = (SELECT min(granules_scanned) FROM results) AS same_granules,
       row_count
FROM results;

DROP TABLE facts;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
