-- The word of the build of a tracked index that every delete reaches it names the build's transaction (32 bits): a read whose snapshot began after it ended leaves the heap out.
-- VACUUM freezes it once no snapshot can still see that transaction running, and a frozen one stays heard: 2^31 transactions later a 32-bit comparison would call it a transaction
-- of the future, and every read would go back to the heap with nothing to set it right.
CREATE EXTENSION pg_sift_test CASCADE;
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
VACUUM tf;
SELECT track_xid AS frozen_xid, heard FROM pg_temp.track('tf_i');
DELETE FROM tf WHERE id <= 100;
VACUUM tf;
SELECT track_xid AS frozen_xid, heard FROM pg_temp.track('tf_i');
SET enable_seqscan = off;
SELECT count(*), sum(v) FROM tf WHERE g = 3;

DROP TABLE tf;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
