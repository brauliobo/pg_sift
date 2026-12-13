\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET maintenance_work_mem = '1MB';
CREATE TABLE samples (id int, v int) WITH (autovacuum_enabled = false);
DO $$
BEGIN
  FOR i IN 1..20 LOOP
    EXECUTE format('CREATE INDEX sample_%s ON samples USING sift_store_test (id)', i);
    PERFORM sift._test_f2_init(('sample_' || i)::regclass);
    PERFORM sift._test_f2_alloc(('sample_' || i)::regclass, 1);
  END LOOP;
END $$;
SELECT count(*) = 0 AS released FROM pg_backend_memory_contexts WHERE name = 'sift cache fsm allocs';
SELECT start AS base FROM sift._test_f2_alloc('sample_1', 1024) \gset
\o /dev/null
SELECT sift._test_f2_release('sample_1', :base + i, 1, CASE WHEN i = 0 THEN 'none' ELSE 'future' END)
FROM generate_series(0, 1022, 2) i;
\o
SELECT start = :base AS reusable FROM sift._test_f2_alloc('sample_1', 1);
\o /dev/null
SELECT sift._test_f2_release('sample_1', :base + i, 1, 'none') FROM generate_series(1, 1023, 2) i;
SELECT sift._test_f2_reclaim('sample_1');
\o
SELECT start >= :base + 1024 AS skips_pinned FROM sift._test_f2_alloc('sample_1', 2);
SELECT sum(nblocks_out) AS recovered, bool_and(start BETWEEN :base AND :base + 1023) AS from_holes
FROM sift._test_f2_alloc_stream('sample_1', 512);
SELECT sift._test_f2_check('sample_1');
DROP TABLE samples;
CREATE TABLE samples (id int, v int) WITH (autovacuum_enabled = false);
INSERT INTO samples SELECT i, i % 11 FROM generate_series(1, 4096) i;
CREATE TABLE reference AS SELECT * FROM samples WHERE v = 3;
CREATE INDEX sample_col ON samples USING sift_col (v, id);
BEGIN;
SELECT start AS gap FROM sift._test_f2_alloc('sample_col', 1024) \gset
\o /dev/null
SELECT sift._test_f2_release('sample_col', :gap + i, 1, 'none') FROM generate_series(0, 1022, 2) i;
\o
ROLLBACK;
SELECT sift._test_f2_sweep('sample_col') AS swept;
VACUUM samples;
SET enable_seqscan = off;
SET sift.backend_cache_kb = 0;
SELECT sift._test_f2_plan_cache(true) IS NOT NULL AS reset;
WITH actual AS MATERIALIZED (SELECT * FROM samples WHERE v = 3)
SELECT count(*) AS differences FROM ((TABLE actual EXCEPT ALL TABLE reference) UNION ALL (TABLE reference EXCEPT ALL TABLE actual)) d;
SELECT counts[4] > 0 AND counts[5] > 0 AS private_snapshot FROM sift._test_f2_plan_cache(true) counts;
RESET sift.backend_cache_kb;
SELECT count(*) AS issues FROM sift.check('sample_col', true);
SELECT cache_total FROM sift._test_col_dict_cache() \gset
SELECT current_setting('server_version_num')::int >= 180000 AS pg18 \gset
\if :pg18
WITH contexts AS MATERIALIZED (SELECT * FROM pg_backend_memory_contexts)
SELECT :cache_total >= sum(total_bytes) AS accounted FROM contexts
WHERE name = 'SiftCacheBudgetTrack' OR path[1:2] = (SELECT path FROM contexts WHERE name = 'SiftBackendCacheContext') \gset
\else
SELECT :cache_total >= sum(total_bytes) AS accounted FROM pg_backend_memory_contexts
WHERE name IN ('SiftBackendCacheContext', 'SiftCacheBudgetTrack') OR parent = 'SiftBackendCacheContext' \gset
\endif
SELECT :'accounted'::boolean AS accounted;
SELECT count(*) = 5 AND bool_and(backend_visits > 0) AS snapshot_visited FROM sift._test_phases()
WHERE phase_id = 'core.cache.snapshot' AND unit = 'count' AND resource_id IN (
  'admit_directory.visits',
  'load.visits',
  'register_container.visits',
  'release_container_slot.visits',
  'tracking_slot.visits');
SELECT count(*) = 19 AND bool_and(backend_visits > 0) AS reclaim_visited FROM sift._test_phases()
WHERE phase_id = 'core.fsm.reclaim' AND unit = 'count' AND resource_id IN (
  'add_orphans.visits',
  'coalesce.visits',
  'cut_into_classes.visits',
  'finish_run.visits',
  'fsm_coalesce_classes.visits',
  'fsm_quarantine_refresh.visits',
  'fsm_queue_summarize.visits',
  'fsm_repack_lists_newlog_try.visits',
  'fsm_repack_write_try.visits',
  'fsm_sort_begin.visits',
  'fsm_xlog_release_own.visits',
  'merge_runs.visits',
  'note_page.visits',
  'orphan_runs.visits',
  'plan_slab_move.visits',
  'queue_summary.visits',
  'release_orphans.visits',
  'repack_lists.visits',
  'split_runs.visits');
DROP TABLE samples, reference;
DROP EXTENSION pg_sift_test, pg_sift;
