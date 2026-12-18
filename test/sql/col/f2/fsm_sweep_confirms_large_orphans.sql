-- Orphans over half of a small index are freed by one sweep, in one statement of a fresh session: a second walk under the same hold names the
-- same metapage, allocator root, extents and orphan ranges, so no evidence from an earlier statement or backend is needed. The index then
-- checks clean, with every block owned.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = notice;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;

CREATE TABLE fso_items (id int, score bigint) WITH (autovacuum_enabled = false);
INSERT INTO fso_items SELECT x, x FROM generate_series(1, 2000) x;
CREATE INDEX fso_idx ON fso_items USING sift_col (id, score);
SELECT sum(nblocks_out) AS leaked FROM sift._test_f2_alloc_stream('fso_idx', 32);
SELECT 100 * 32 > 50 * (pg_relation_size('fso_idx') / current_setting('block_size')::int) AS orphans_over_half;
SELECT sift._test_f2_sweep('fso_idx') AS freed;
SELECT sift._test_f2_sweep('fso_idx') AS freed_again;
SELECT count(*) AS problems FROM sift.check('fso_idx', true);

DROP TABLE fso_items;
DROP EXTENSION pg_sift_test, pg_sift;
