-- What a hot standby must cancel before it replays the reuse of blocks a snapshot may still read: the record of the snapshot conflict (an nbtree REUSE_PAGE record naming the
-- index) at the transaction that released them. Two writers that hand blocks back:
--   1. the reclaim of the allocator, when the free metadata blocks do not hold the pages of all the lists and only the queue is rewritten first: the data extent that matured
--      in that pass keeps the transaction that released it, and the pass that joins it to the free lists logs the conflict at it;
--   2. the fold of pending deletes that drops every settled page of a chain: the conflict at the newest transaction of the pages it drops.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_walinspect;
CREATE EXTENSION dblink;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\set VERBOSITY terse
CREATE FUNCTION pg_temp.conflicts(rel regclass, since pg_lsn, horizon text DEFAULT NULL) RETURNS int8 LANGUAGE sql AS
$$ SELECT count(*) FROM pg_get_wal_records_info(since, pg_current_wal_flush_lsn())
   WHERE record_type = 'REUSE_PAGE' AND description ~ ('/' || pg_relation_filenode(rel) || ',')
	 AND (horizon IS NULL OR description ~ ('snapshotConflictHorizon: 0:' || horizon || ',')) $$;

-- 1. 11 extents of every class and one matured with its transaction, one still waiting and one metadata page in the queue, with 9 free metadata blocks: the lists need 12 pages
CREATE TABLE t (v int);
CREATE INDEX t_idx ON t USING sift_store_test (v);
SELECT sift._test_f2_init('t_idx');
CREATE TEMP TABLE ext AS SELECT n, (sift._test_f2_alloc('t_idx', n)).start AS s FROM unnest(ARRAY[1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024]) n;
SELECT (sift._test_f2_alloc('t_idx', 1)).start AS waiting \gset
SELECT (sift._test_f2_alloc('t_idx', 1)).start AS matured \gset
SELECT sift._test_f2_meta_alloc('t_idx') AS meta \gset
SELECT count(sift._test_f2_meta_alloc('t_idx')) AS metadata_pages FROM generate_series(1, 4);
SELECT sift._test_f2_release('t_idx', :matured, 1, 'now');
SELECT sift._test_f2_release('t_idx', :waiting, 1, 'future');
SELECT count(sift._test_f2_release('t_idx', s, n, 'none')) AS released FROM ext;
SELECT sift._test_f2_release('t_idx', :meta, 1, 'none');
SELECT sift._test_f2_fsm('t_idx');
SELECT pg_current_wal_insert_lsn() AS lsn \gset
SELECT sift._test_f2_reclaim('t_idx') AS reclaimed;
SELECT pg_switch_wal() AS flushed \gset
SELECT pg_temp.conflicts('t_idx', :'lsn') AS reclaim_conflicts;
SELECT sift._test_f2_fsm('t_idx'), sift._test_f2_check('t_idx');

-- 2. updates two readers see in turn: the fold settles the old addresses the readers may still read; once the last reader is gone the fold drops the settled pages, and the last one
--    it drops (nothing of the chain is kept) is logged as a conflict at the update that wrote it
CREATE TABLE o (id int PRIMARY KEY, v int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO o SELECT i, i FROM generate_series(1, 20000) i;
VACUUM (FREEZE) o;
SELECT format('dbname=%L user=%L port=%L host=%L', current_database(), current_user, current_setting('port'), split_part(current_setting('unix_socket_directories'), ',', 1)) AS conn \gset
SELECT dblink_connect('first_reader', :'conn'), dblink_connect('next_reader', :'conn');
SELECT dblink_exec('first_reader', 'BEGIN ISOLATION LEVEL REPEATABLE READ');
SELECT n AS first_view FROM dblink('first_reader', 'SELECT count(*) FROM o') AS r(n int8);
UPDATE o SET id = id + 20000 WHERE id BETWEEN 1 AND 1500;
SELECT dblink_exec('next_reader', 'BEGIN ISOLATION LEVEL REPEATABLE READ');
SELECT n AS next_view FROM dblink('next_reader', 'SELECT count(*) FROM o') AS r(n int8);
BEGIN;
UPDATE o SET id = id + 20000 WHERE id BETWEEN 1501 AND 3000;
SELECT pg_current_xact_id()::text AS last_update \gset
COMMIT;
SELECT dblink_exec('first_reader', 'COMMIT');
DELETE FROM o WHERE id BETWEEN 3101 AND 3164;
SELECT dblink_exec('next_reader', 'COMMIT');
SELECT dblink_disconnect('first_reader'), dblink_disconnect('next_reader');
SELECT pg_current_wal_insert_lsn() AS lsn \gset
VACUUM o;
SELECT pg_switch_wal() AS flushed \gset
SELECT pg_temp.conflicts('o', :'lsn', :'last_update') AS conflicts_at_last_update;
SELECT count(*) AS rows, sum(id) AS ids FROM o;
SELECT count(*) AS problems FROM sift.check('o');

DROP TABLE t, o;
DROP EXTENSION dblink;
DROP EXTENSION pg_walinspect;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
