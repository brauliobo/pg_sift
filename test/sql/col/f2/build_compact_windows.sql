\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=64,stage_fanin_cap=2';
SET maintenance_work_mem = '512kB';
SET max_parallel_maintenance_workers = 2;
CREATE TABLE samples (id int, day date, amount int, label text)
    WITH (parallel_workers = 2, autovacuum_enabled = off);
INSERT INTO samples
SELECT i * 7919 % 16384, date '2020-01-01' + i % 16, i % 101, md5(i::text)
FROM generate_series(1, 16384) i;
VACUUM (FREEZE, ANALYZE) samples;
CREATE INDEX samples_col ON samples USING sift_col (id, day, amount, label)
    WITH (key_order = 'id, day', preagg = 'off');
SELECT 'merge', workers_launched > 0, spilled_slices > 2, reduce_passes > 0,
       peak_stage_bytes <= 384 * 1024 FROM sift._test_build_stats();
SET sift.test_compact_parallel_workers = 2;
DELETE FROM samples WHERE id % 7 = 0;
VACUUM (FREEZE, PARALLEL 2) samples;
SELECT sift.merge('samples_col', true) IS NOT NULL, NOT EXISTS (SELECT FROM sift.check('samples_col', true));
DROP INDEX samples_col;
SET maintenance_work_mem = '2MB';
SET temp_file_limit = 0;
CREATE INDEX samples_col ON samples USING sift_col (id, day, amount, label)
    WITH (key_order = 'id, day', time_slice = 'day', preagg = 'off');
RESET temp_file_limit;
SELECT 'pool', workers_launched > 0, peak_stage_bytes BETWEEN 1 AND 1536 * 1024 FROM sift._test_build_stats();
SELECT 'stage', count(*) = 8, bool_and(backend_visits > 0) FROM sift._test_phases()
WHERE phase_id = 'col.build.stage' AND unit = 'count' AND resource_id IN (
    'part_weights.visits', 'reserve_pool.visits', 'f2_stage_begin.visits', 'f2_stage_scan_done.visits',
    'stage_spilled.visits', 'store_slice.visits', 'write_to_spill.visits', 'stage_next.visits');
UPDATE samples SET amount = amount + 1 WHERE id % 5 = 0;
SELECT sift._test_f2_compact_step('samples_col', 0, 1) <> 'failed';
VACUUM (FREEZE, PARALLEL 2) samples;
SELECT 'maintenance', NOT busy FROM sift.maintain('samples_col');
SELECT 'plan', count(*) = 9, bool_and(backend_visits > 0),
       max(backend_visits) FILTER (WHERE resource_id = 'epoch_end.visits') <=
       64 * max(backend_visits) FILTER (WHERE resource_id = 'epoch_ordered.visits') FROM sift._test_phases()
WHERE phase_id = 'col.compact.plan' AND unit = 'count' AND resource_id IN (
    'compact_write_slice.visits', 'run_share.visits', 'share_directories.visits', 'share_of.visits',
    'epoch_end.visits', 'epoch_ordered.visits', 'plan_groups.visits', 'compact_plan_all_cut.visits', 'compact_walk.visits');
SELECT 'overlap', count(*) = 4, max(backend_visits) FILTER (WHERE resource_id = 'plan_overlap.visits') > 0
FROM sift._test_phases() WHERE phase_id = 'col.compact.plan' AND unit = 'count' AND resource_id IN (
    'plan_overlap.visits', 'attach_l2_overlaps.visits', 'marks_overlap.visits', 'compact_pressure_target.visits');
SET sift.agg_force = on;
CREATE TEMP VIEW totals AS SELECT day, count(*), sum(amount) FROM samples GROUP BY day;
CREATE TEMP TABLE indexed AS TABLE totals;
SET sift.enable_agg = off;
SET sift.enable_col_scan = off;
SELECT 'parity', NOT EXISTS (TABLE indexed EXCEPT ALL TABLE totals),
       NOT EXISTS (TABLE totals EXCEPT ALL TABLE indexed), count(*) = 16 FROM indexed;
SELECT 'integrity', NOT EXISTS (SELECT FROM sift.check('samples_col', true));
DROP TABLE indexed;
DROP VIEW totals;
RESET sift.test_limits;
CREATE TABLE changes (id int PRIMARY KEY, amount int, label text) USING sift_table;
INSERT INTO changes SELECT id, amount, label FROM samples;
UPDATE changes SET amount = amount + 1 WHERE id % 4 = 0;
UPDATE changes SET amount = amount + 1 WHERE id % 4 = 1;
DELETE FROM changes WHERE id % 5 = 0;
SELECT 'churn', NOT busy FROM sift.maintain('changes');
CREATE TEMP VIEW wanted AS
    SELECT id, amount + (id % 4 IN (0, 1))::int, label FROM samples WHERE id % 5 <> 0;
SELECT 'changes', NOT EXISTS (TABLE changes EXCEPT ALL TABLE wanted),
       NOT EXISTS (TABLE wanted EXCEPT ALL TABLE changes);
DROP VIEW wanted;
DROP TABLE changes;
DROP TABLE samples;
DROP EXTENSION pg_sift_test, pg_sift;
