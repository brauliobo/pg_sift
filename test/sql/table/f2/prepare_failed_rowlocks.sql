-- A PREPARE TRANSACTION that fails after the row locks of its rows were marked held by a prepared transaction (here: a transaction identifier in use) aborts, and the marks go with its
-- holders: only the rows of the transaction that did prepare stay marked.
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
CREATE TABLE pfr (id int) USING sift_table WITH (autovacuum_enabled = off);
INSERT INTO pfr SELECT g FROM generate_series(1, 4) g;
SELECT sift._test_rowlock_prepared() AS marked_before;
BEGIN;
SELECT id FROM pfr WHERE id = 1 FOR UPDATE;
PREPARE TRANSACTION 'pfr_gid';
SELECT sift._test_rowlock_prepared() AS marked_prepared;
BEGIN;
SELECT id FROM pfr WHERE id >= 2 ORDER BY id FOR SHARE;
PREPARE TRANSACTION 'pfr_gid';
SELECT sift._test_rowlock_prepared() AS marked_after_failed;
ROLLBACK PREPARED 'pfr_gid';
SELECT id FROM pfr ORDER BY id FOR UPDATE;
SELECT sift._test_rowlock_prepared() AS marked_at_end;
DROP TABLE pfr;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
