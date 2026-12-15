-- sift.check(index, heapallindexed) on a Format 2.0 sift_col index compares the addresses of the rows the heap shows to a snapshot with those the index returns: on an empty index and an
-- empty heap (nothing to sort), on rows in a micro-slab and in parts, after DELETE and UPDATE, and many times in one transaction (a scan the check leaves open is a warning at its commit), and after TRUNCATE.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE TABLE hc (id int PRIMARY KEY, n int);
CREATE INDEX hc_idx ON hc USING sift_col (id, n);
SELECT count(*) AS problems FROM sift.check('hc_idx', heapallindexed => true);
SELECT sift.col_verify('hc_idx', true);

INSERT INTO hc VALUES (1, 1);
SELECT count(*) AS problems FROM sift.check('hc_idx', heapallindexed => true);
INSERT INTO hc SELECT i, i % 10 FROM generate_series(2, 5000) i;
SELECT count(*) AS problems FROM sift.check('hc_idx', heapallindexed => true);
DELETE FROM hc WHERE id % 7 = 0;
UPDATE hc SET n = n + 1 WHERE id % 5 = 0;
SELECT count(*) AS problems FROM sift.check('hc_idx', heapallindexed => true);
SELECT sift.col_verify('hc_idx', true);
SELECT sift.verify('hc_idx', true);

BEGIN;
SELECT count(*) AS problems FROM generate_series(1, 200) i, LATERAL (SELECT 1 FROM sift.check('hc_idx', heapallindexed => true) LIMIT 1) c;
COMMIT;

TRUNCATE hc;
SELECT count(*) AS problems FROM sift.check('hc_idx', heapallindexed => true);

-- an index that follows no changes holds the rows of the versions an UPDATE or DELETE left until its VACUUM: the heap not showing them is no problem
CREATE TABLE hc_off (id int PRIMARY KEY, n int) WITH (autovacuum_enabled = false);
INSERT INTO hc_off SELECT i, i FROM generate_series(1, 3000) i;
CREATE INDEX hc_off_idx ON hc_off USING sift_col (id, n) WITH (track_changes = off);
UPDATE hc_off SET n = n + 1 WHERE id % 3 = 0;
DELETE FROM hc_off WHERE id % 7 = 0;
SELECT count(*) AS problems FROM sift.check('hc_off_idx', heapallindexed => true);
SELECT count(*) FROM hc_off;
SELECT count(*) AS problems FROM sift.check('hc_off_idx', heapallindexed => true);

-- a row the heap shows and the index lacks is a row of sift.check each time it is asked: the report takes no index out of service
UPDATE pg_index SET indisready = false WHERE indexrelid = 'hc_off_idx'::regclass;
INSERT INTO hc_off VALUES (5000, 1);
UPDATE pg_index SET indisready = true WHERE indexrelid = 'hc_off_idx'::regclass;
SELECT problem, regexp_replace(detail, '\([0-9]+,[0-9]+\)', '(b,o)') AS detail FROM sift.check('hc_off_idx', heapallindexed => true);
SELECT problem, regexp_replace(detail, '\([0-9]+,[0-9]+\)', '(b,o)') AS detail FROM sift.check('hc_off_idx', heapallindexed => true);
SELECT count(*) AS in_service FROM hc_off WHERE id = 5000;

-- one pass over the index and one over the heap whatever the budget: 8192 rows whose addresses the key order shuffles and a set of 1024 addresses (8 windows of a check by
-- block ranges), so the heap tuples above the kept blocks are looked up in the index by address; a tuple missing at the head of the heap (in the set) and one at its tail
-- (looked up) are each found, and the check writes no temporary file
CREATE FUNCTION passes(regclass) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	found bigint;
BEGIN
	PERFORM set_config(g, '0', false) FROM unnest('{sift.test_check_index_passes, sift.test_check_heap_passes, sift.test_check_rechecks}'::text[]) g;
	SELECT count(*) INTO found FROM sift.check($1, heapallindexed => true);
	RETURN 'problems=' || found || ' index_full_passes=' || current_setting('sift.test_check_index_passes') ||
		' heap_passes=' || current_setting('sift.test_check_heap_passes') || ' rechecked=' || (current_setting('sift.test_check_rechecks')::int > 0);
END $$;
\pset format unaligned
\pset tuples_only on
SET sift.test_limits = 'check_heap_tids=1024';
CREATE TABLE hs (id int, n int) WITH (autovacuum_enabled = false, fillfactor = 50);
INSERT INTO hs SELECT i, i FROM generate_series(1, 8192) i ORDER BY (i * 7919) % 8192;
CREATE INDEX hs_head ON hs USING sift_col (id, n) WITH (track_changes = off);
CREATE INDEX hs_tail ON hs USING sift_col (n, id) WITH (track_changes = off);
SELECT pg_relation_size('hs') / current_setting('block_size')::int > 8 AS blocks_past_the_set;
DO $$ BEGIN PERFORM pg_stat_force_next_flush(); END $$;
SELECT temp_bytes AS temp_before FROM pg_stat_database WHERE datname = current_database() \gset
SELECT passes('hs_head');
DO $$ BEGIN PERFORM pg_stat_force_next_flush(); END $$;
SELECT temp_bytes - :temp_before AS temp_bytes FROM pg_stat_database WHERE datname = current_database();
UPDATE pg_index SET indisready = false WHERE indexrelid = 'hs_head'::regclass;
UPDATE hs SET n = -1 WHERE ctid = '(0,1)';
UPDATE pg_index SET indisready = true WHERE indexrelid = 'hs_head'::regclass;
UPDATE pg_index SET indisready = false WHERE indexrelid = 'hs_tail'::regclass;
INSERT INTO hs VALUES (9000, 9000);
UPDATE pg_index SET indisready = true WHERE indexrelid = 'hs_tail'::regclass;
SELECT (ctid::text::point)[0] = 0 AS head_block FROM hs WHERE n = -1;
SELECT (ctid::text::point)[0] = pg_relation_size('hs') / current_setting('block_size')::int - 1 AS tail_block FROM hs WHERE id + 0 = 9000;
SELECT problem, regexp_replace(detail, '\(([0-9]+),[0-9]+\)', '(\1,o)') AS detail FROM sift.check('hs_head', heapallindexed => true);
SELECT problem, regexp_replace(detail, '\(([0-9]+),[0-9]+\)', '(\1,o)') AS detail FROM sift.check('hs_tail', heapallindexed => true);
SELECT passes('hs_tail');

CREATE TABLE moved (id int NOT NULL, value int NOT NULL, pad text NOT NULL) WITH (autovacuum_enabled = false, fillfactor = 70);
INSERT INTO moved SELECT i, i, repeat('x', 200) FROM generate_series(1, 2048) i;
CREATE INDEX moved_idx ON moved USING sift_col (id, value) WITH (key_order = 'id', track_changes = 'ctid', preagg = 'off');
DELETE FROM moved WHERE id = 1024;
VACUUM moved;
UPDATE moved SET value = value + 1 WHERE id IN (1, 2048);
SELECT EXISTS (SELECT FROM sift.col_extents('moved_idx') WHERE what = 'col_delta') AS has_moves;
SET sift.test_limits = 'check_heap_tids=4096';
SELECT passes('moved_idx');
SET sift.test_limits = 'check_heap_tids=1024';
SELECT passes('moved_idx');
RESET sift.test_limits;

-- a row the deletion vector holds dead for the snapshot is not in the index, whether written at its address or moved there, and whether the address is in the set or looked up:
-- the rows of ids 2048 (moved, tail), 2047 (tail), 1 (moved, head) and 2 (head) are deleted in the vector in turn, the heap keeps them, and each check names the lowest
SELECT id, ctid FROM moved WHERE id IN (1, 2, 2047, 2048) ORDER BY id;
CREATE FUNCTION missing(lim text) RETURNS text LANGUAGE sql AS $$
	SELECT set_config('sift.test_limits', 'check_heap_tids=' || lim, false);
	SELECT lim || ': ' || passes('moved_idx') || ' ' || coalesce((SELECT string_agg(detail, '; ') FROM sift.check('moved_idx', heapallindexed => true)), 'none')
$$;
SELECT sift._test_f2_dv_append('moved_idx', part_id, NULL, part_gen, 0, 2047) FROM sift.parts('moved_idx');
\c
SELECT missing('1024') UNION ALL SELECT missing('4096');
SELECT sift._test_f2_dv_append('moved_idx', part_id, NULL, part_gen, 0, 2046) FROM sift.parts('moved_idx');
\c
SELECT missing('1024') UNION ALL SELECT missing('4096');
SELECT sift._test_f2_dv_append('moved_idx', part_id, NULL, part_gen, 0, 0) FROM sift.parts('moved_idx');
\c
SELECT missing('1024') UNION ALL SELECT missing('4096');
SELECT sift._test_f2_dv_append('moved_idx', part_id, NULL, part_gen, 0, 1) FROM sift.parts('moved_idx');
\c
SELECT missing('1024') UNION ALL SELECT missing('4096');
RESET sift.test_limits;
\pset format aligned
\pset tuples_only off

DROP TABLE hc, hc_off, hs, moved;
DROP FUNCTION passes(regclass), missing(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
