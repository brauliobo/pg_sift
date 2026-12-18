-- Regression test for Phase 1+2 build speed, worker stage temp reduction,
-- calibrated partition count, dedicated spill BufFiles, and multi-epoch time_slice
-- builds without part explosion (col/f2/build/{p1_summary,stage_slice,stage_merge,stage_cursor,build}.c).
\set ON_ERROR_STOP on
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
-- small tables that still split into several key ranges in a parallel build
SET sift.test_limits = 'par_range_granules=1';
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
--    worker stage temp <= 36 bytes per input row, calibrated nparts, bounded BufFileSeeks, check == 0.
--    The stage spill budget is independent of the preagg mode.
\set stage_rows 80000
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
FROM generate_series(1, :stage_rows) i; -- forces multi-worker stage spill under 2MB maintenance_work_mem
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
SELECT pg_temp.db_temp_bytes() - :t0 AS db_temp_bytes \gset

SELECT :db_temp_bytes > 0 AS db_temp_observed,
       :db_temp_bytes <= :stage_rows * 36 AS db_temp_bounded,
       ambuild_temp_bytes <= :stage_rows * 36 AS ambuild_temp_bounded,
       spilled_slices > 0 AS did_spill,
       workers_launched >= 1 AS used_workers,
       buf_file_seeks <= spilled_slices * 2 + 32 AS bounded_seeks,
       stage_chunks_encoded > 0 AND stage_chunks_decoded >= stage_chunks_encoded AS chunks_ok
FROM sift._test_build_stats();

SELECT count(*) = 0 AS stage_check_clean FROM sift.check('facts_stage_idx', heapallindexed => true);
SELECT sift._test_f2_check_keys('facts_stage_idx') ~ ' exact$' AS stage_keys_exact;
SELECT sift_helpers.f2_same('SELECT status, count(*), round(sum(val1)::numeric, 2), round(sum((metrics->>''m00'')::float8)::numeric, 2) FROM facts WHERE entity_id BETWEEN 10 AND 40 GROUP BY status ORDER BY status') AS stage_parity;

-- 1b. Calibrated nparts under serial budget (maintenance_work_mem = 3MB -> part_target ~ 1.125MB):
--     Calibrated est_final_bytes targets 2..4 parts.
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

-- 3. 48-epoch time_slice = 'month' non-time-sorted build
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

-- 4. 400-epoch time_slice = 'day' build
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

\set ECHO none
\pset format unaligned
\pset tuples_only on
SET work_mem = '4MB';
SET temp_file_limit = -1;
CREATE TEMP TABLE epoch_work (
    fmt text, workers int, days int, staged bool, geometry bool, keys_ok bool, clean bool, daily bool, bytes bigint
);

-- Ordered unique keys force staging even when the sample fits in one range.
-- The reduce pass row keeps its rows in one range (fewer than a parallel range holds), so one merge takes every slice.
SELECT format('SET sift.format_version = %L', fmt),
       format('SET sift.test_limits = %L', CASE WHEN fmt = '2.1' AND workers = 2 AND days = 256
              THEN 'f2_granule_rows=1024,stage_fanin_cap=2' ELSE 'f2_granule_rows=64' END),
       format('SET max_parallel_maintenance_workers = %s', workers),
       format('SET maintenance_work_mem = %L', mem),
       'CREATE TABLE epoch_rows (entity_id int, event_date date, amount int)
        WITH (autovacuum_enabled = false, parallel_workers = 2)',
       format($q$INSERT INTO epoch_rows
                  SELECT e, date '1999-12-31' + d, e + d
                  FROM generate_series(1, 32) e CROSS JOIN generate_series(0, %s - 1) d ORDER BY e, d$q$, days),
       'VACUUM (FREEZE, ANALYZE) epoch_rows',
       'CREATE TEMP TABLE expected_days AS SELECT event_date, count(*), sum(amount) FROM epoch_rows GROUP BY 1',
       'SET sift.test_par_workers = 0',
       $q$CREATE UNIQUE INDEX epoch_idx ON epoch_rows USING sift_col (entity_id, event_date) INCLUDE (amount)
          WITH (key_order = 'entity_id, event_date', time_slice = 'day', preagg = 'off')$q$,
       format($q$INSERT INTO epoch_work
          WITH actual AS (SELECT event_date, count(*), sum(amount) FROM epoch_rows GROUP BY 1)
          SELECT current_setting('sift.format_version'), %1$s, %2$s,
                 workers_launched = %1$s AND current_setting('sift.test_par_workers')::int = %1$s
                 AND stage_chunks_encoded > 0 AND write_payload_rows = 32 * %2$s
                 AND ambuild_temp_files <= 4 AND (reduce_passes > 0 OR ambuild_temp_bytes = 0)
                 AND (current_setting('sift.format_version') <> '2.1' OR %1$s <> 2 OR %2$s <> 256 OR reduce_passes > 0),
                 partitions >= 1 AND parts_written = %2$s * partitions AND
                 (SELECT count(*) = %2$s * partitions AND sum(rows) = 32 * %2$s FROM sift.parts('epoch_idx') WHERE level > 0),
                 sift._test_f2_check_keys('epoch_idx') ~ ' exact$',
                 NOT EXISTS (SELECT FROM sift.check('epoch_idx', heapallindexed => true)),
                 NOT EXISTS ((TABLE actual EXCEPT ALL TABLE expected_days) UNION ALL
                             (TABLE expected_days EXCEPT ALL TABLE actual)),
                 ambuild_temp_bytes
          FROM sift._test_build_stats(), sift._test_build_unique_stats()$q$, workers, days),
       'DROP TABLE expected_days, epoch_rows'
FROM (VALUES ('2.0'), ('2.1')) f(fmt)
CROSS JOIN (VALUES (0, '1MB'), (2, '8MB')) w(workers, mem)
CROSS JOIN (VALUES (16), (64), (256)) d(days)
ORDER BY fmt, workers, days \gexec

WITH steps AS (
    SELECT *, lag(bytes, 1, 0) OVER (PARTITION BY fmt, workers ORDER BY days) AS previous_bytes FROM epoch_work
)
SELECT fmt, workers, days, staged, geometry, keys_ok, clean, daily,
       previous_bytes = 0 OR bytes <= 5 * previous_bytes AS linear_temp
FROM steps ORDER BY fmt, workers, days;
DROP TABLE epoch_work;

SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '1MB';
SET temp_file_limit = 0;
CREATE TABLE epoch_edge (id int, d date, amount int) WITH (autovacuum_enabled = false);
INSERT INTO epoch_edge
SELECT e, d, e FROM generate_series(1, 8) e,
    unnest(ARRAY[date '-infinity', '1999-12-31', '2000-01-01', 'infinity', NULL]) d;
INSERT INTO epoch_edge VALUES (2, '2000-01-01', -1);
\set edge_build 'CREATE UNIQUE INDEX edge_idx ON epoch_edge USING sift_col (id, d) INCLUDE (amount) NULLS NOT DISTINCT WITH (key_order = ''id, d'', time_slice = ''day'', preagg = ''off'')'
SELECT sift_helpers.statement_outcome(:'edge_build') LIKE '23505 %' AS rejected \gset
SELECT 'duplicate', :'rejected'::bool, parts_written_before_error = 0, write_payload_rows = 0
FROM sift._test_build_unique_stats();
BEGIN;
DELETE FROM epoch_edge WHERE amount < 0;
:edge_build;
SELECT 'no temp', parts_written = 5, ambuild_temp_bytes = 0, write_payload_rows = 41
FROM sift._test_build_stats(), sift._test_build_unique_stats();
COMMIT;
SELECT 'endpoints', count(*) = 40, sum(amount) = 180, count(*) FILTER (WHERE d IS NULL) = 8 FROM epoch_edge;
SELECT 'deletes', count(*) = 0 FROM sift.check('edge_idx', heapallindexed => true);
DROP TABLE epoch_edge;
RESET sift.format_version;
SET sift.test_limits = 'par_range_granules=1';
RESET temp_file_limit;
RESET work_mem;
\pset format aligned
\pset tuples_only off
\set ECHO all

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
