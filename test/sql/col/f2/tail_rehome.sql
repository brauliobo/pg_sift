\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET maintenance_work_mem = '8MB';
SET work_mem = '4MB';
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
CREATE TABLE events (id bigint PRIMARY KEY, k bigint NOT NULL, amount bigint) WITH (autovacuum_enabled = false);
CREATE TABLE expected AS SELECT g AS id, g % 97 AS amount FROM generate_series(0, 79) g;
CREATE INDEX events_col ON events USING sift_col (k, id, amount) WITH (key_order = 'k', track_changes = 'id');
SELECT * FROM sift._test_f2_alloc('events_col', 1024) \gset
\o /dev/null
SELECT sift._test_f2_split_many('events_col', 1, NULL, 79, 1);
INSERT INTO events SELECT id, id, amount FROM expected;
SELECT sift._test_f2_slab_flush('events_col', part_id, key_lo) FROM sift._test_f2_partitions('events_col');
SELECT sift._test_f2_pack_tails('events_col');
SELECT sift._test_f2_release('events_col', :start, :nblocks_out, 'old');
SELECT sift._test_f2_reclaim('events_col');
SELECT sift._test_f2_tail_relocate('events_col');
\o
SELECT windows > 1 AND peak_holders BETWEEN 1 AND 32 AND moved > 0 AND hw_after BETWEEN 1 AND hw_before - 1 AS rehomed
FROM sift._test_f2_rehome_stats();
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET sift.enable_agg = off;
WITH actual AS MATERIALIZED (SELECT id, amount FROM events WHERE k >= 0)
SELECT count(*) AS differences FROM ((TABLE actual EXCEPT ALL TABLE expected) UNION ALL (TABLE expected EXCEPT ALL TABLE actual)) d;
SELECT count(*) AS issues FROM sift.check('events_col', true);
SELECT count(*) = 8 AND bool_and((backend_visits > 0) = (resource_id <> 'tail_slab_run_start.visits')) AS visited FROM sift._test_phases()
WHERE phase_id = 'col.tail.rehome' AND unit = 'count' AND resource_id IN (
    'rehome_run.visits', 'rehome_begin.visits', 'admit_list.visits', 'tail_collect.visits', 'tail_rehome_manifest.visits',
    'tail_relist.visits', 'fsm_rehome_cut.visits', 'tail_slab_run_start.visits');
DROP TABLE events, expected;
RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_indexonlyscan;
RESET sift.enable_agg;
RESET sift.test_create_format1;
RESET sift.async_maintenance;
RESET maintenance_work_mem;
RESET work_mem;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET jit;
RESET client_min_messages;
DROP EXTENSION pg_sift_test, pg_sift;
