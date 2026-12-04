-- Regression test for Phase 1+2 build speed, worker stage temp reduction,
-- calibrated partition count, dedicated spill BufFiles, and multi-epoch time_slice
-- builds without part explosion (col/f2/build/{p1_summary,stage_slice,stage_merge,stage_cursor,build}.c).
\set ON_ERROR_STOP on
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE FUNCTION pg_temp.db_temp_bytes() RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE b bigint;
BEGIN
	PERFORM pg_stat_clear_snapshot();
	SELECT temp_bytes INTO b FROM pg_stat_database WHERE datname = current_database();
	RETURN b;
END $$;

-- 1. Multi-column + JSONB parallel spilled build:
--    worker stage temp <= 1.8x final Layer A size, calibrated nparts, bounded BufFileSeeks, check == 0.
CREATE TABLE facts (
	id bigint,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	kind_id int2 NOT NULL,
	status text NOT NULL,
	val1 float8 NOT NULL,
	val2 float8 NOT NULL,
	dims jsonb NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);

INSERT INTO facts
SELECT i,
       1 + ((i * 773) % 500),
       date '2020-01-01' + ((i * 97) % 1460),
       (i % 16)::int2,
       (ARRAY['new', 'open', 'closed', 'paused'])[1 + i % 4],
       ((i % 500) + 1) * 0.25,
       ((i % 300) + 1) * 0.5,
       jsonb_build_object(
           'region', 'r' || lpad((i % 24)::text, 2, '0'),
           'tier', 't' || (i % 6),
           'items', jsonb_build_array(
               jsonb_build_object('code', 'k' || (i % 12), 'qty', (i % 20) + 1),
               jsonb_build_object('code', 'k' || ((i + 5) % 12), 'qty', ((i + 3) % 20) + 1),
               jsonb_build_object('code', 'k' || ((i + 9) % 12), 'qty', ((i + 7) % 20) + 1)
           )
       ),
       jsonb_build_object(
           'm00', ((i % 41) + 1) * 0.5,
           'm01', ((i % 37) + 1) * 0.25,
           'm02', ((i % 29) + 1) * 1.0,
           'm03', ((i % 23) + 1) * 0.75
       )
FROM generate_series(1, 80000) i; -- 80k rows forces multi-worker stage spill under 2MB maintenance_work_mem to verify temp/parts ratio and seek reduction
VACUUM (FREEZE, ANALYZE) facts;

SET max_parallel_maintenance_workers = 2;
SET min_parallel_table_scan_size = 0;
SET maintenance_work_mem = '2MB';

SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_temp.db_temp_bytes() AS t0 \gset
CREATE INDEX facts_stage_idx ON facts USING sift_col (
	entity_id, event_date, kind_id, status, val1, val2, dims, metrics
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'dims.region text, dims.tier text, dims.items[]{code text, qty int}, metrics.* float8'
);
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_temp.db_temp_bytes() - :t0 AS db_temp_bytes,
       (SELECT sum(bytes) FROM sift.parts('facts_stage_idx')) AS parts_bytes,
       (SELECT count(*) FROM sift.parts('facts_stage_idx')) AS nparts \gset

SELECT :db_temp_bytes > 0 AS db_temp_observed,
       :db_temp_bytes * 10 <= :parts_bytes * 18 AS db_temp_le_1_8x,
       ambuild_temp_bytes * 10 <= :parts_bytes * 18 AS ambuild_temp_le_1_8x,
       spilled_slices > 0 AS did_spill,
       workers_launched >= 1 AS used_workers,
       buf_file_seeks <= spilled_slices * 2 + 32 AS bounded_seeks,
       stage_chunks_encoded > 0 AND stage_chunks_decoded >= stage_chunks_encoded AS chunks_ok
FROM sift._test_build_stats();

SELECT count(*) = 0 AS stage_check_clean FROM sift.check('facts_stage_idx', heapallindexed => true);
SELECT sift._test_f2_check_keys('facts_stage_idx') ~ ' exact$' AS stage_keys_exact;
SELECT sift_helpers.f2_same('SELECT status, count(*), round(sum(val1)::numeric, 2), round(sum((metrics->>''m00'')::float8)::numeric, 2) FROM facts WHERE entity_id BETWEEN 10 AND 40 GROUP BY status ORDER BY status') AS stage_parity;

-- 1b. Calibrated nparts under serial budget (maintenance_work_mem = 3MB -> part_target ~ 1.125MB):
--     Layer A is ~1.8 MB so calibrated est_final_bytes targets 2..4 parts (not over-partitioned).
DROP INDEX facts_stage_idx;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '3MB';
CREATE INDEX facts_cal_idx ON facts USING sift_col (
	entity_id, event_date, kind_id, status, val1, val2, dims, metrics
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'dims.region text, dims.tier text, dims.items[]{code text, qty int}, metrics.* float8'
);
SELECT (SELECT count(*) FROM sift.parts('facts_cal_idx')) BETWEEN 2 AND 4 AS calibrated_nparts,
       (SELECT count(*) FROM sift.check('facts_cal_idx', heapallindexed => true)) = 0 AS cal_check_clean;
SET max_parallel_maintenance_workers = 2;
DROP TABLE facts;

-- 2. 24-epoch time_slice = 'year' non-time-sorted build (key_order = 'entity_id, event_date'):
--    must NOT thrash/explode parts beyond 1 part per epoch per partition.
CREATE TABLE facts_ep (
	id bigint,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	val1 float8 NOT NULL,
	dims jsonb NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);

INSERT INTO facts_ep
SELECT i,
       1 + ((i * 773) % 200),
       (date '2003-01-01' + ((i % 24) || ' years')::interval + ((i % 28) || ' days')::interval)::date,
       ((i % 100) + 1) * 0.5,
       jsonb_build_object('kind', 'k' || (i % 8))
FROM generate_series(1, 48000) i;
VACUUM (FREEZE, ANALYZE) facts_ep;

SET maintenance_work_mem = '2MB';
CREATE INDEX facts_ep_idx ON facts_ep USING sift_col (
	entity_id, event_date, val1, dims
) WITH (
	key_order = 'entity_id, event_date',
	time_slice = 'year',
	paths = 'dims.kind text'
);

SELECT (SELECT count(*) FROM sift.parts('facts_ep_idx')) <= partitions * 24 AS ep24_bounded_parts,
       partitions >= 2 AS ep24_multi_partition,
       (SELECT count(*) FROM sift.parts('facts_ep_idx')) = parts_written AS ep24_parts_match
FROM sift._test_build_stats();
SELECT sift._test_f2_check_keys('facts_ep_idx') ~ ' exact$' AS ep24_keys_exact;
SELECT count(*) = 0 AS ep24_check_clean FROM sift.check('facts_ep_idx', heapallindexed => true);
SELECT sift_helpers.f2_same('SELECT extract(year FROM event_date)::int AS yr, count(*), round(sum(val1)::numeric, 2) FROM facts_ep GROUP BY 1 ORDER BY 1') AS ep24_year_parity,
       sift_helpers.f2_same('SELECT count(*), round(sum(val1)::numeric, 2) FROM facts_ep WHERE entity_id = 42 AND event_date >= ''2015-01-01'' AND event_date < ''2018-01-01''') AS ep24_window_parity;

-- 3. 48-epoch time_slice = 'month' non-time-sorted build (>32 epochs exercises epoch overflow pass cleanly)
DROP INDEX facts_ep_idx;
TRUNCATE facts_ep;
INSERT INTO facts_ep
SELECT i,
       1 + ((i * 773) % 101),
       (date '2021-01-01' + ((i % 48) || ' months')::interval + ((i % 25) || ' days')::interval)::date,
       ((i % 80) + 1) * 0.25,
       jsonb_build_object('kind', 'k' || (i % 6))
FROM generate_series(1, 48000) i;
VACUUM (FREEZE, ANALYZE) facts_ep;

CREATE INDEX facts_ep48_idx ON facts_ep USING sift_col (
	entity_id, event_date, val1, dims
) WITH (
	key_order = 'entity_id, event_date',
	time_slice = 'month',
	paths = 'dims.kind text'
);
SELECT (SELECT count(*) FROM sift.parts('facts_ep48_idx')) <= partitions * 48 AS ep48_bounded_parts,
       (SELECT count(*) FROM sift.check('facts_ep48_idx', heapallindexed => true)) = 0 AS ep48_check_clean,
       sift_helpers.f2_same('SELECT date_trunc(''month'', event_date) AS mo, count(*), round(sum(val1)::numeric, 2) FROM facts_ep GROUP BY 1 ORDER BY 1') AS ep48_month_parity
FROM sift._test_build_stats();

-- 4. 400-epoch time_slice = 'day' build: the overflow epochs spill to several files by the pass that opens them, the last file spilling again
DROP INDEX facts_ep48_idx;
TRUNCATE facts_ep;
INSERT INTO facts_ep
SELECT i,
       1 + ((i * 773) % 101),
       date '2022-01-01' + (i * 7919) % 400,
       ((i % 80) + 1) * 0.25,
       jsonb_build_object('kind', 'k' || (i % 6))
FROM generate_series(1, 40000) i;
VACUUM (FREEZE, ANALYZE) facts_ep;

CREATE INDEX facts_ep400_idx ON facts_ep USING sift_col (
	entity_id, event_date, val1, dims
) WITH (
	key_order = 'entity_id, event_date',
	time_slice = 'day',
	paths = 'dims.kind text'
);
SELECT (SELECT count(*) FROM sift.parts('facts_ep400_idx')) <= partitions * 400 AS ep400_bounded_parts,
       (SELECT count(*) FROM sift.check('facts_ep400_idx', heapallindexed => true)) = 0 AS ep400_check_clean,
       sift_helpers.f2_same('SELECT event_date, count(*), round(sum(val1)::numeric, 2) FROM facts_ep GROUP BY 1 ORDER BY 1') AS ep400_day_parity
FROM sift._test_build_stats();

DROP TABLE facts_ep;
RESET maintenance_work_mem;
RESET min_parallel_table_scan_size;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET client_min_messages;
RESET jit;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
