-- The blocks that a write into an existing store takes are listed in the memory of that write, and go with it. A write that uses up every block it took (15 pages of
-- data and the header page fill one run of 16) has none to give back, and left its list in CacheMemoryContext until the session ended: 34 kB after 250 writes.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE UNLOGGED TABLE wm (v int);
CREATE INDEX wm_idx ON wm USING sift_store_test (v);
CREATE FUNCTION write_segments(n int) RETURNS int8 LANGUAGE plpgsql AS $$
DECLARE cache_bytes int8;
BEGIN
	FOR i IN 1..n LOOP
		PERFORM sift._test_seg_drop('wm_idx', sift._test_seg_write('wm_idx', 15 * 8152, 0));
	END LOOP;
	SELECT used_bytes INTO cache_bytes FROM pg_backend_memory_contexts WHERE name = 'CacheMemoryContext';
	RETURN cache_bytes;
END $$;
SELECT write_segments(20) > 0 AS warm;
SELECT - write_segments(1) + write_segments(250) < 16 * 1024 AS cache_stays_flat;
SELECT sift._test_check('wm_idx') >= 0 AS consistent;
DROP TABLE wm;
DROP FUNCTION write_segments(int);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
