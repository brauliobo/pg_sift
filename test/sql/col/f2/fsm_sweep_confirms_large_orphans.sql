-- Orphans over half of a small index that a failed writer left (an aborted allocation, which leaves a hint) are freed by one sweep in one
-- statement: a second walk under the same hold names the same metapage, allocator root, extents and orphan ranges, so no evidence from an
-- earlier statement or backend is needed. The same orphans committed with nothing to explain them, which only a reference the walk missed
-- makes, are kept.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = notice;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;

CREATE TABLE fso_failed (id int, score bigint) WITH (autovacuum_enabled = false);
INSERT INTO fso_failed SELECT x, x FROM generate_series(1, 2000) x;
CREATE INDEX fso_failed_idx ON fso_failed USING sift_col (id, score);
CREATE TABLE fso_unexplained (LIKE fso_failed) WITH (autovacuum_enabled = false);
INSERT INTO fso_unexplained SELECT x, x FROM generate_series(1, 2000) x;
CREATE INDEX fso_unexplained_idx ON fso_unexplained USING sift_col (id, score);

BEGIN;
SELECT sum(nblocks_out) AS leaked FROM sift._test_f2_alloc_stream('fso_failed_idx', 32);
ROLLBACK;
SELECT 100 * 32 > 50 * (pg_relation_size('fso_failed_idx') / current_setting('block_size')::int) AS orphans_over_half;
SELECT sift._test_f2_sweep('fso_failed_idx') AS freed;
SELECT sift._test_f2_sweep('fso_failed_idx') AS freed_again;
SELECT count(*) AS problems FROM sift.check('fso_failed_idx', true);

SELECT sum(nblocks_out) AS leaked FROM sift._test_f2_alloc_stream('fso_unexplained_idx', 32);
SELECT sift._test_f2_sweep('fso_unexplained_idx') AS freed_unexplained;

DROP TABLE fso_failed, fso_unexplained;
DROP EXTENSION pg_sift_test, pg_sift;
