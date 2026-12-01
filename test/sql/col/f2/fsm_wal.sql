\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;

CREATE TABLE events (value_num int);
CREATE INDEX events_idx ON events USING sift_store_test (value_num);
SELECT sift._test_f2_init('events_idx');
CREATE TEMP TABLE facts AS
SELECT (sift._test_f2_alloc('events_idx', 1)).start AS ref_id FROM generate_series(1, 48);
SELECT count(sift._test_f2_release('events_idx', ref_id, 1, 'none')) = 48 AS released FROM facts;

SELECT pg_current_wal_insert_lsn() AS wal_start \gset
SELECT (sift._test_f2_alloc('events_idx', 1)).start = (SELECT min(ref_id) FROM facts) AS lowest_block_reused;
SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'wal_start') < 3072 AS reclaim_wal_bounded;
SELECT sift._test_f2_check('events_idx') LIKE 'parts=0 quarantined=16/16 %' AS remaining_queue_checked;

DROP TABLE facts, events;
DROP EXTENSION pg_sift_test, pg_sift;
