\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE samples (id int) WITH (autovacuum_enabled = false);
CREATE INDEX sample_idx ON samples USING sift_store_test (id);
SELECT sift._test_f2_init('sample_idx');
CREATE TEMP TABLE runs AS
SELECT i, (sift._test_f2_alloc('sample_idx', 1024)).start FROM generate_series(1, 10) i;
\o /dev/null
SELECT sift._test_f2_release('sample_idx', start, 1024, 'future_blocks') FROM runs WHERE i < 10 ORDER BY i;
\o
SELECT start AS target FROM runs WHERE i = 10 \gset
SELECT sift._test_f2_release('sample_idx', :target, 1, 'none');
\o /dev/null
SELECT sift._test_f2_release('sample_idx', :target + 1, 1023, 'future_blocks');
\o
BEGIN;
SELECT pg_stat_get_xact_blocks_fetched('sample_idx'::regclass) AS reads \gset
SELECT start = :target AS reused FROM sift._test_f2_alloc('sample_idx', 1);
SELECT pg_stat_get_xact_blocks_fetched('sample_idx'::regclass) - :reads < 48 AS bounded;
COMMIT;
SELECT sift._test_f2_check('sample_idx') LIKE 'parts=0 quarantined=10239/10239 %' AS intact;
SELECT count(*) = 8 AND bool_and(backend_visits > 0) AS directory_visited FROM sift._test_phases()
WHERE phase_id = 'core.fsm.directory' AND unit = 'count' AND resource_id IN (
  'fsm_queue_load.visits',
  'fsm_queue_select.visits',
  'fsm_reclaim_batch.visits',
  'queue_head_record.visits',
  'read_tree.visits',
  'reclaim_head.visits',
  'repair_path.visits',
  'write_tree.visits');
DROP TABLE samples;
DROP EXTENSION pg_sift_test, pg_sift;
