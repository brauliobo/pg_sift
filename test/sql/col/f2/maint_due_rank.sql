-- The maint_due of sift.status: a pending-delete chain shorter than a fold (SIFT_PEND_DEL_FOLD_PAGES) does not hide a backlog of level-0 parts to compact; alone, it is still named.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE TABLE d (v int);
CREATE INDEX d_idx ON d USING sift_col (v);
SELECT count(sift._test_f2_add_part('d_idx', 1, NULL, 100, i * 1000, i * 1000 + 1)) AS l0_parts FROM generate_series(0, 7) i;
SELECT maint_due, l0_parts FROM sift.status('d_idx');
SELECT sift._test_f2_delete('d_idx', 1, NULL, 1, 5, 3, 1);
SELECT sift._test_f2_pending('d_idx', 1, NULL);
SELECT maint_due, l0_parts FROM sift.status('d_idx');

CREATE TABLE e (v int);
CREATE INDEX e_idx ON e USING sift_col (v);
SELECT sift._test_f2_add_part('e_idx', 1, NULL, 100, 0, 1) > 0 AS added;
SELECT sift._test_f2_delete('e_idx', 1, NULL, 1, 5, 3, 1);
SELECT sift._test_f2_pending('e_idx', 1, NULL);
SELECT maint_due, l0_parts FROM sift.status('e_idx');

DROP TABLE d, e;
DROP EXTENSION pg_sift_test, pg_sift;
