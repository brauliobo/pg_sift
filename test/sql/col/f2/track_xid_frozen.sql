-- The word of the build of a tracked index that every delete reaches it names the build's transaction (32 bits): a read whose snapshot began after it ended leaves the heap out.
-- VACUUM freezes it once no snapshot can still see that transaction running, and a frozen one stays heard: 2^31 transactions later a 32-bit comparison would call it a transaction
-- of the future, and every read would go back to the heap with nothing to set it right. A hot standby that does not feed its xmin back sees the freeze replayed: its snapshots that may
-- still see the build running are cancelled first (a snapshot conflict at the build's transaction, an nbtree REUSE_PAGE record naming the index).
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_walinspect;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\set VERBOSITY terse
CREATE FUNCTION pg_temp.track(index regclass, OUT track_xid xid, OUT heard bool) RETURNS record LANGUAGE C STRICT AS 'pg_sift', 'sift_test_f2_track_xid';

CREATE TABLE tf (id int, g int, v int) WITH (autovacuum_enabled = false);
INSERT INTO tf SELECT i, i % 10, i FROM generate_series(1, 5000) i;
CREATE INDEX tf_i ON tf USING sift_col (id, g, v) WITH (track_changes = 'ctid');
SELECT track_xid::text::int8 > 2 AS build_xid, heard FROM pg_temp.track('tf_i');
SELECT track_xid AS build_xid, pg_current_wal_insert_lsn() AS lsn FROM pg_temp.track('tf_i') \gset
VACUUM tf;
SELECT pg_switch_wal() AS flushed \gset
SELECT count(*) AS freeze_conflicts FROM pg_get_wal_records_info(:'lsn', pg_current_wal_flush_lsn())
 WHERE record_type = 'REUSE_PAGE' AND description ~ ('/' || pg_relation_filenode('tf_i') || ',') AND description ~ ('snapshotConflictHorizon: 0:' || :'build_xid' || ',');
SELECT track_xid AS frozen_xid, heard FROM pg_temp.track('tf_i');
DELETE FROM tf WHERE id <= 100;
VACUUM tf;
SELECT track_xid AS frozen_xid, heard FROM pg_temp.track('tf_i');
SET enable_seqscan = off;
SELECT count(*), sum(v) FROM tf WHERE g = 3;

DROP TABLE tf;
DROP EXTENSION pg_walinspect;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
