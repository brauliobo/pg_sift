CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
CREATE TABLE sh (id int);
INSERT INTO sh SELECT generate_series(1, 100);
CREATE INDEX sh_ix ON sh USING sift_col (id);
SELECT array_agg(id ORDER BY id) AS original FROM sh \gset
SET enable_seqscan = off;

SELECT (sift._test_f2_alloc('sh_ix', 64)).start AS base \gset
SELECT sift._test_f2_release('sh_ix', :base, 64, 'none');
BEGIN;
DECLARE reader CURSOR FOR SELECT id FROM sh WHERE id > 0;
MOVE 1 FROM reader;
SELECT NOT lock_skipped AS no_lock, blocks_truncated, file_blocks <= :base AS unwritten
FROM sift._test_f2_tail_shrink('sh_ix');
SELECT sift._test_f2_extend_file('sh_ix', :base + 16) AS written \gset
SELECT lock_skipped AS reader_blocks_cut FROM sift._test_f2_tail_shrink('sh_ix');
COMMIT;
SELECT blocks_truncated >= 16 AS cut FROM sift._test_f2_tail_shrink('sh_ix');

SELECT (sift._test_f2_alloc('sh_ix', 64)).start AS hole \gset
SELECT (sift._test_f2_alloc('sh_ix', 1)).start AS last_block \gset
SELECT sift._test_f2_extend_file('sh_ix', :last_block + 1) AS written \gset
SELECT sift._test_f2_release('sh_ix', :hole, 64, 'none');
BEGIN;
DECLARE reader CURSOR FOR SELECT id FROM sh WHERE id > 0;
MOVE 1 FROM reader;
SELECT NOT lock_skipped AS interior_only FROM sift._test_f2_tail_shrink('sh_ix');
COMMIT;
SELECT sift._test_f2_release('sh_ix', :last_block, 1, 'none');
SELECT blocks_truncated >= 65 AS coalesced FROM sift._test_f2_tail_shrink('sh_ix');
SELECT array_agg(id ORDER BY id) = :'original'::int[] AS intact FROM sh WHERE id > 0;
DROP TABLE sh;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
