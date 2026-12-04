-- The source of rows of an index of format major 2 for Sift Aggregate's operators (col/f2/agg/bridge.c: Streaming Aggregate, Top-N, window and join leaves) asks the heap of a batch's rows at once
-- (agg/vet.c): the visibility map is trusted for a batch after one look at the version of the manifest, from shared memory and not from Block 0 at each heap page, and the rows of a part whose
-- inserts settled skip the heap. The index blocks a scan reads stay those of its parts however many heap pages its rows are on, and every answer is the heap's: rows an UPDATE or a DELETE
-- ended, rows the transaction inserted and deleted, the slab, a cursor read again, and a VACUUM that moved the manifest on.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;

-- one row in ten of each heap page: the rows of a granule are on hundreds of pages
CREATE TABLE fs (id int, g int, v int) WITH (autovacuum_enabled = false, fillfactor = 10);
INSERT INTO fs SELECT i, i % 5, i FROM generate_series(1, 20000) i;
CREATE INDEX fs_col ON fs USING sift_col (id, g, v) WITH (key_order = 'id');
VACUUM fs;
SELECT pg_relation_size('fs') / 8192 > 500 AS many_heap_pages;

CREATE FUNCTION same(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text; plan text := ''; l text;
BEGIN
	SET LOCAL sift.agg_force = on;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP plan := plan || l; END LOOP;
	EXECUTE 'SELECT md5(string_agg(r::text, ''|'' ORDER BY r::text)) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.agg_force = off;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(string_agg(r::text, ''|'' ORDER BY r::text)) FROM (' || q || ') r' INTO b;
	SET LOCAL sift.enable_agg = on;
	RETURN (CASE WHEN a IS DISTINCT FROM b THEN 'DIFFERENT' ELSE 'same' END) || ' ' || (CASE WHEN plan ~ 'Custom Scan \(Sift ' THEN 'node' ELSE 'normal' END) || ' ' || q;
END $$;

CREATE VIEW queries AS SELECT unnest(ARRAY[
	'SELECT id, sum(v) FROM fs GROUP BY id ORDER BY id',
	'SELECT id, count(*), max(g) FROM fs WHERE id > 15000 GROUP BY id ORDER BY id',
	'SELECT id, v FROM fs ORDER BY id DESC LIMIT 7'
]) AS q;

-- 1. All-visible and settled: the scan reads the blocks of the index (tens), not one more for each heap page its rows are on (over a thousand)
SELECT same(q) FROM queries;
SET sift.agg_force = on;
SELECT pg_stat_force_next_flush();
SELECT idx_blks_read + idx_blks_hit AS b0 FROM pg_statio_user_indexes WHERE indexrelname = 'fs_col' \gset
SELECT count(*), sum(s) FROM (SELECT id, sum(v) s FROM fs GROUP BY id ORDER BY id) q;
SELECT pg_stat_force_next_flush();
SELECT idx_blks_read + idx_blks_hit - :b0 < pg_relation_size('fs') / 8192 / 10 AS settled_reads_bounded FROM pg_statio_user_indexes WHERE indexrelname = 'fs_col';

-- 2. Rows an UPDATE and a DELETE ended and rows inserted since (the slab): their pages are not all-visible, the parts are not settled
UPDATE fs SET v = v + 1 WHERE id % 37 = 0;
DELETE FROM fs WHERE id % 53 = 0;
INSERT INTO fs SELECT i, i % 5, i FROM generate_series(20001, 20500) i;
RESET sift.agg_force;
SELECT same(q) FROM queries;
SET sift.agg_force = on;
SELECT pg_stat_force_next_flush();
SELECT idx_blks_read + idx_blks_hit AS b1 FROM pg_statio_user_indexes WHERE indexrelname = 'fs_col' \gset
SELECT count(*), sum(s) FROM (SELECT id, sum(v) s FROM fs GROUP BY id ORDER BY id) q;
SELECT pg_stat_force_next_flush();
SELECT idx_blks_read + idx_blks_hit - :b1 < pg_relation_size('fs') / 8192 / 10 AS dirty_reads_bounded FROM pg_statio_user_indexes WHERE indexrelname = 'fs_col';

-- 3. The transaction's own inserts and deletes, a cursor read again from the start, and a later command that sees what the cursor does not
BEGIN;
INSERT INTO fs SELECT i, i % 5, -i FROM generate_series(30001, 30300) i;
DELETE FROM fs WHERE id BETWEEN 100 AND 400;
UPDATE fs SET v = 0 WHERE id BETWEEN 19000 AND 19100;
DECLARE c SCROLL CURSOR FOR SELECT count(*), sum(s) FROM (SELECT id, sum(v) s FROM fs GROUP BY id ORDER BY id) q;
FETCH c;
DELETE FROM fs WHERE id BETWEEN 30001 AND 30100;
MOVE BACKWARD ALL IN c;
FETCH c;
CLOSE c;
RESET sift.agg_force;
SELECT same(q) FROM queries;
SET sift.enable_agg = off;
SELECT count(*), sum(v) FROM fs;
RESET sift.enable_agg;
ROLLBACK;

-- 4. A VACUUM after the deletes moves the manifest on: the map it marks all-visible is held to the new parts
VACUUM fs;
SELECT same(q) FROM queries;
SET sift.agg_force = on;
SELECT pg_stat_force_next_flush();
SELECT idx_blks_read + idx_blks_hit AS b2 FROM pg_statio_user_indexes WHERE indexrelname = 'fs_col' \gset
SELECT count(*), sum(s) FROM (SELECT id, sum(v) s FROM fs GROUP BY id ORDER BY id) q;
SELECT pg_stat_force_next_flush();
SELECT idx_blks_read + idx_blks_hit - :b2 < pg_relation_size('fs') / 8192 / 10 AS vacuumed_reads_bounded FROM pg_statio_user_indexes WHERE indexrelname = 'fs_col';
SET sift.enable_agg = off;
SELECT count(*), sum(v) FROM fs;
RESET sift.enable_agg;
RESET sift.agg_force;

-- 5. The relcache entry of the index invalidated while the source opens it (sift.test_col_rel_inval): the source keeps what it read of the index
SET sift.test_col_rel_inval = on;
SELECT same(q) FROM queries;
RESET sift.test_col_rel_inval;

DROP VIEW queries;
DROP FUNCTION same(text);
DROP TABLE fs;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
