-- The abort of a transaction, and of a subtransaction, marks the slots of the indexes whose files it created dead in the registry of the manifests in shared memory. When the area of
-- their snapshots cannot be attached there (sift.test_dsm_fail names manifest_drop_snap), nothing is raised in the abort: the session lives on, and the next writer that attaches the
-- area retires the snapshots the dead slots kept.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET enable_seqscan = off;
\set VERBOSITY terse

BEGIN;
CREATE TABLE ab (id int, v int);
CREATE INDEX ab_i ON ab USING sift_col (id, v);
INSERT INTO ab SELECT g, g FROM generate_series(1, 100) g;
SELECT count(*) FROM ab WHERE id > 0;
SELECT sift._test_shm_manifest_served('ab_i') AS served_in_transaction;
SET sift.test_dsm_fail = 'manifest_drop_snap';
ROLLBACK;
SELECT current_setting('sift.test_dsm_fail') = '' AS session_lives_after_abort;

BEGIN;
SAVEPOINT s;
CREATE TABLE sb (id int, v int);
CREATE INDEX sb_i ON sb USING sift_col (id, v);
INSERT INTO sb SELECT g, g FROM generate_series(1, 100) g;
SELECT count(*) FROM sb WHERE id > 0;
SELECT sift._test_shm_manifest_served('sb_i') AS served_in_savepoint;
SET sift.test_dsm_fail = 'manifest_drop_snap';
ROLLBACK TO SAVEPOINT s;
SELECT current_setting('sift.test_dsm_fail') = '' AS savepoint_rolled_back;
COMMIT;

-- The registry still serves the indexes of the database
CREATE TABLE ok (id int, v int);
CREATE INDEX ok_i ON ok USING sift_col (id, v);
INSERT INTO ok SELECT g, g FROM generate_series(1, 100) g;
SELECT count(*) FROM ok WHERE id > 0;
SELECT sift._test_shm_manifest_served('ok_i') AS served_after_aborts;
DROP TABLE ok;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
