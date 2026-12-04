-- A commit of the manifest that fails before block 0 changes (its extents find no room in the release queue: sift.test_dsm_fail names manifest_reserve) leaves the registry in shared memory
-- serving the version block 0 still has: the slot is marked held for the new version only once nothing can fail before the switch.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_maintenance_workers = 0;
SET sift.test_create_format1 = off;
SET enable_seqscan = off;
\set VERBOSITY terse
CREATE FUNCTION pg_temp.state_of(stmt text) RETURNS text LANGUAGE plpgsql AS
$$ BEGIN EXECUTE stmt; RETURN 'ok'; EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE; END $$;

CREATE TABLE hd (id int, v int) WITH (autovacuum_enabled = false);
CREATE INDEX hd_i ON hd USING sift_col (id, v);
INSERT INTO hd SELECT g, g FROM generate_series(1, 100) g;
SELECT sift.col_maintain('hd_i');
SELECT count(*) FROM hd WHERE id > 0;
SELECT sift._test_shm_manifest_served('hd_i') AS served;
INSERT INTO hd SELECT g, g FROM generate_series(101, 200) g;
SET sift.test_dsm_fail = 'manifest_reserve';
SELECT pg_temp.state_of($$SELECT sift.col_maintain('hd_i')$$) AS failed_commit;
RESET sift.test_dsm_fail;
SELECT count(*) FROM hd WHERE id > 0;
SELECT sift._test_shm_manifest_served('hd_i') AS served_after_failed_commit;
SELECT sift.col_maintain('hd_i');
SELECT count(*) FROM hd WHERE id > 0;
SELECT count(*) AS check_issues FROM sift.check('hd_i');

-- Pre-WAL manifest_reserve failure inside an explicit SAVEPOINT in a single transaction:
-- buf0 and partition locks must be released cleanly so subsequent writes and reads in the
-- same transaction succeed without self-deadlock and leave zero orphan blocks. The commit marked the slot held before it locked Block 0, and the failure lets the hold go: the
-- slot is not served until the next commit publishes it again.
INSERT INTO hd SELECT g, g FROM generate_series(201, 300) g;
BEGIN;
SAVEPOINT sp_mf_reserve;
SET LOCAL sift.test_dsm_fail = 'manifest_reserve';
SELECT sift.col_maintain('hd_i');
ROLLBACK TO SAVEPOINT sp_mf_reserve;
SELECT sift._test_shm_manifest_served('hd_i') AS served_in_same_tx;
SELECT sift.col_maintain('hd_i') AS maintain_in_same_tx;
SELECT count(*) FROM hd WHERE id > 0;
COMMIT;

-- Same pre-WAL failure on direct sift_mf_run_change (sift_manifest_split, combine = false)
-- and inside a PL/pgSQL EXCEPTION block followed immediately by writes and reads.
INSERT INTO hd SELECT g, g FROM generate_series(301, 400) g;
SELECT sift.col_maintain('hd_i');
SET sift.test_dsm_fail = 'sift_shm_mc,manifest_reserve';
SELECT pg_temp.state_of($$SELECT sift._test_f2_split('hd_i', 1, NULL, 1000)$$) AS failed_split;
RESET sift.test_dsm_fail;
SELECT sift._test_f2_split('hd_i', 1, NULL, 1000) > 1 AS split_ok;
INSERT INTO hd SELECT g, g FROM generate_series(1001, 1050) g;
SELECT sift.col_maintain('hd_i') AS maintain_after_split;
SELECT count(*) FROM hd WHERE id > 0;
VACUUM hd;
SELECT count(*) AS check_problems FROM sift.check('hd_i', true);

-- A commit that fails after it marked the slot held and before its record (sift.test_dsm_fail names manifest_held) lets go of the hold: the index was not created by the
-- transaction, so its abort does not mark the slot dead, and a slot left held would never be served again
INSERT INTO hd SELECT g, g FROM generate_series(2001, 2100) g;
SET sift.test_dsm_fail = 'manifest_held';
SELECT pg_temp.state_of($$SELECT sift.col_maintain('hd_i')$$) AS failed_after_hold;
RESET sift.test_dsm_fail;
SELECT count(*) FROM hd WHERE id > 0;
SELECT sift._test_shm_manifest_served('hd_i') AS served_after_failed_hold;
SELECT sift.col_maintain('hd_i') AS maintain_after_failed_hold;
SELECT count(*) FROM hd WHERE id > 0;
SELECT sift._test_shm_manifest_served('hd_i') AS served_after_maintain;

DROP TABLE hd;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
