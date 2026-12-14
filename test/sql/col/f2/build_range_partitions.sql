\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;

CREATE TABLE fact AS
SELECT i * 773 % 1000 + 1 AS item_id, timestamp '2024-01-01' + i * interval '1 second' AS ts, hashint8(i) AS value
FROM generate_series(1, 80000) i; -- At least eight runs at 1 MB make point pruning measurable.
VACUUM (FREEZE, ANALYZE) fact;
BEGIN;
SET LOCAL maintenance_work_mem = '1MB';
SET LOCAL temp_file_limit = '0';
CREATE INDEX fact_sift_idx ON fact USING sift_col (item_id, ts, value) WITH (key_order = 'item_id, ts', preagg = 'off');
SELECT count(DISTINCT part_id) = 1 AS direct_build, sum(nrows) = 80000 AS all_rows
FROM sift.col_granules('fact_sift_idx');
ROLLBACK;
BEGIN;
SET LOCAL maintenance_work_mem = '1MB';
SET LOCAL temp_file_limit = -1;
CREATE INDEX fact_sift_idx ON fact USING sift_col (item_id, ts, value) WITH (key_order = 'item_id, ts', preagg = 'off');
WITH ranges AS (
    SELECT min(d.key_lo) AS lo, lag(max(d.key_hi)) OVER (ORDER BY p.key_lo NULLS FIRST) AS prev_hi, sum(d.nrows) AS nrows
    FROM sift._test_f2_partitions('fact_sift_idx') p,
         LATERAL sift._test_f2_parts('fact_sift_idx', p.part_id, p.key_lo) d
    GROUP BY p.part_id, p.key_lo
)
SELECT count(*) >= 2 AS partitioned, bool_and(prev_hi < lo) AS disjoint, sum(nrows) = 80000 AS all_rows FROM ranges;

CREATE FUNCTION fact_plan(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, TIMING OFF) ' || q INTO plan;
    RETURN plan->0->'Plan';
END $$;

SELECT sift._test_f2_prune_counters(true) IS NOT NULL AS counters_reset;
DO $$ BEGIN EXECUTE 'EXPLAIN (COSTS OFF) SELECT count(*), sum(value), min(ts) FROM fact WHERE item_id = 42'; END $$;
SELECT pg_stat_get_xact_blocks_fetched('fact_sift_idx'::regclass) AS b0 \gset
WITH point AS MATERIALIZED (
    SELECT fact_plan('SELECT count(*), sum(value), min(ts) FROM fact WHERE item_id = 42') AS p
)
SELECT p->>'Custom Plan Provider' = 'Sift Aggregate' AS sift_aggregate,
       (p #>> '{Sift,Granules,Scanned}')::int BETWEEN 1 AND 2 AS granules_pruned,
       (sift._test_f2_prune_counters(false))[1] BETWEEN 1 AND 2 AS parts_pruned
FROM point \gset
SELECT pg_stat_get_xact_blocks_fetched('fact_sift_idx'::regclass) - :b0 AS point_blocks \gset
SELECT pg_stat_get_xact_blocks_fetched('fact_sift_idx'::regclass) AS b1 \gset
WITH whole AS MATERIALIZED (
    SELECT fact_plan('SELECT count(*), sum(value + 1), min(ts) FROM fact WHERE value >= 0') AS p
)
SELECT :'sift_aggregate'::bool AS sift_aggregate, :'granules_pruned'::bool AS granules_pruned,
       :'parts_pruned'::bool AS parts_pruned,
       :point_blocks * 4 < pg_stat_get_xact_blocks_fetched('fact_sift_idx'::regclass) - :b1 AS buffers_pruned
FROM whole;

SELECT count(*) AS point_count, sum(value) AS point_sum, min(ts) AS point_min
FROM fact WHERE item_id = 42 \gset
SET LOCAL sift.enable_agg = off;
SELECT (count(*), sum(value), min(ts)) = (:point_count, :point_sum, :'point_min'::timestamp) AS point_parity
FROM fact WHERE item_id = 42;
COMMIT;

-- The indexed payload exceeds maintenance_work_mem and cannot stage under temp_file_limit = 0, so the build writes overlapping runs repaired by merge.
CREATE TABLE batch AS
SELECT i * 773 % 1000 + 1 AS item_id,
       (SELECT string_agg(encode(sha512((i * 37 + k)::text::bytea), 'hex'), '') FROM generate_series(1, 25) k) AS payload
FROM generate_series(1, 4000) i;
VACUUM (FREEZE, ANALYZE) batch;
SET maintenance_work_mem = '1MB';
SET temp_file_limit = '0';
CREATE INDEX batch_sift_idx ON batch USING sift_col (item_id, payload) WITH (key_order = 'item_id');
RESET temp_file_limit;

CREATE FUNCTION batch_overlap(OUT parts bigint, OUT depth numeric) LANGUAGE sql AS $$
    WITH ranges AS MATERIALIZED (SELECT * FROM sift._test_f2_parts('batch_sift_idx', 1, NULL))
    SELECT count(*), avg((SELECT count(*) FROM ranges b WHERE a.key_lo BETWEEN b.key_lo AND b.key_hi))
    FROM ranges a
$$;
SELECT parts >= 16 AS many_parts, depth >= 4 AS heavy_overlap FROM batch_overlap();
BEGIN;
SET LOCAL temp_file_limit = '0';
SELECT sift.merge('batch_sift_idx', force => true) = 0 AS overlap_repair_skipped;
ROLLBACK;
SET maintenance_work_mem = '32MB';
SELECT sift.merge('batch_sift_idx', force => true) > 0 AS merged;
SELECT depth <= 2 AS narrow_overlap FROM batch_overlap();

\set batch_query 'SELECT item_id, payload, count(*) FROM batch GROUP BY 1, 2'
SELECT sift_helpers.plan_has_agg(:'batch_query') AS sift_aggregate,
       result_rows = 4000 AND vs_normal_plan = 0 AS batch_parity
FROM sift_helpers.agg_rows_and_differences(:'batch_query');

DROP FUNCTION batch_overlap(), fact_plan(text);
DROP TABLE batch, fact;
RESET maintenance_work_mem;
RESET random_page_cost;
RESET seq_page_cost;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET client_min_messages;
DROP EXTENSION pg_sift_helpers, pg_sift_test, pg_sift;
