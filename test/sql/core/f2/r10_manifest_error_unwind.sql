-- Format major 2: an error while the new pages of a commit of the manifest are written (sift.test_dsm_fail names chain_write) drops the open record and gives back the buffers
-- it holds before the commit frees the blocks it took, so the statement fails instead of waiting on a lock of its own backend, and the index reads, writes and checks as before.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET statement_timeout = '60s';
\set VERBOSITY terse

CREATE TABLE mu (id int, v int) WITH (autovacuum_enabled = false);
CREATE INDEX mu_c ON mu USING sift_col (id, v);
INSERT INTO mu SELECT g, g FROM generate_series(1, 1000) g;

SET sift.test_dsm_fail = 'chain_write';
INSERT INTO mu SELECT g, g FROM generate_series(1001, 5500) g;
SELECT count(*) FROM mu;
INSERT INTO mu SELECT g, g FROM generate_series(1001, 5500) g;
RESET sift.test_dsm_fail;

INSERT INTO mu SELECT g, g FROM generate_series(1001, 5500) g;
SET sift.enable_agg = on;
SET sift.agg_force = on;
SELECT count(*), sum(v) FROM mu;
SELECT sift._test_f2_check('mu_c') ~ '^parts=' AS consistent;
DROP TABLE mu;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
