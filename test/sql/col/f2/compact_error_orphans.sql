-- A step that fails after it took blocks hands them to the orphan sweep before it gives anything back: a tail move that fails once it wrote below the cut (sift.test_dsm_fail
-- names tail_move), and a compaction by the participants of a VACUUM (PARALLEL 2) whose leader fails after its shares (compact_par_share) or before
-- the outputs of the shares are joined (compact_par_join). The next VACUUM sweeps them: the index has no block that nothing names, and its rows are the heap's.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse
CREATE FUNCTION pg_temp.state_of(stmt text) RETURNS text LANGUAGE plpgsql AS
$$ BEGIN EXECUTE stmt; RETURN 'ok'; EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE; END $$;

CREATE TABLE tm (id int, p text) WITH (autovacuum_enabled = false);
CREATE INDEX tm_i ON tm USING sift_col (id, p) WITH (compression = 'none');
-- Nothing names the hole, so an orphan sweep would free it before the release below does. One is due here, as after failures on this server whose hints overflow: it runs first.
BEGIN;
SELECT count(sift._test_f2_alloc('tm_i', 1)) AS failed_writer;
ROLLBACK;
SELECT sift._test_f2_sweep('tm_i') AS swept;
SELECT (sift._test_f2_alloc('tm_i', 256)).start AS hole \gset
INSERT INTO tm SELECT i, md5(i::text) || md5((i * 997)::text) FROM generate_series(1, 8192) i;
SELECT sift.col_promote('tm_i') IS NOT NULL AS promoted;
DELETE FROM tm WHERE id % 7 = 0;
SELECT sift._test_f2_release('tm_i', :hole, 256, 'none') IS NOT NULL AS released;
SET sift.test_dsm_fail = 'tail_move';
SELECT pg_temp.state_of($$SELECT sift._test_f2_tail_relocate('tm_i')$$) AS failed_move;
RESET sift.test_dsm_fail;
VACUUM tm;
SELECT count(*) AS problems FROM sift.check('tm_i', true);
SELECT count(*) FROM tm WHERE id > 0;

CREATE TABLE items (v int);
CREATE INDEX items_idx ON items USING sift_store_test (v);
SELECT sift._test_f2_init('items_idx') IS NOT NULL AS initialized \gset
SELECT count(sift._test_f2_add_part('items_idx', 1, NULL, 8, 1000 + 100 * g, g * 100, 0, 1)) AS parts FROM generate_series(1, 16) g \gset
SELECT sift._test_f2_pack_tails('items_idx') AS packed \gset
\echo :initialized :parts :packed
SET sift.test_dsm_fail = 'manifest_held';
SELECT pg_temp.state_of($$SELECT sift._test_f2_compact('items_idx', 1, NULL, (SELECT array_agg(part_gen ORDER BY part_gen) FROM sift._test_f2_parts('items_idx', 1, NULL)), false)$$) AS failed_publish \gset
\echo :failed_publish
RESET sift.test_dsm_fail;
DROP TABLE items;

CREATE TABLE fold_items (id int PRIMARY KEY, amount text) WITH (autovacuum_enabled = false, fillfactor = 50);
INSERT INTO fold_items SELECT i, md5(i::text) FROM generate_series(1, 3000) i;
CREATE INDEX fold_items_col ON fold_items USING sift_col (id, amount) WITH (key_order = 'id', track_changes = 'id');
INSERT INTO fold_items SELECT i, md5(i::text) FROM generate_series(3001, 6000) i;
SELECT sift.col_promote('fold_items_col') IS NOT NULL AS promoted \gset
\echo :promoted
UPDATE fold_items SET amount = md5((id * 997)::text) WHERE id = 42 OR id BETWEEN 3100 AND 3800;
SET sift.test_dsm_fail = 'compact_fold_prepared';
SELECT pg_temp.state_of($$SELECT sift._test_f2_compact('fold_items_col', 1, NULL, ARRAY[(SELECT min(part_gen) FROM sift._test_f2_parts('fold_items_col', 1, NULL))])$$) AS failed_fold \gset
\echo :failed_fold
RESET sift.test_dsm_fail;
SELECT sift._test_f2_sweep('fold_items_col') = 0 AS fold_released \gset
SELECT count(*) AS fold_problems FROM sift.check('fold_items_col', true) \gset
\echo :fold_released :fold_problems
DROP TABLE fold_items;

CREATE TABLE tp (id bigint, tenant int, v int) WITH (autovacuum_enabled = false);
CREATE INDEX tp_i ON tp USING sift_col (id, tenant, v) WITH (key_order = 'id');
INSERT INTO tp SELECT i, i % 17, i % 100 FROM generate_series(1, 6000) i;
INSERT INTO tp SELECT i, i % 17, i % 100 FROM generate_series(6001, 12000) i;
INSERT INTO tp SELECT i, i % 17, i % 100 FROM generate_series(12001, 18000) i;
INSERT INTO tp SELECT i, i % 17, i % 100 FROM generate_series(18001, 24000) i;
INSERT INTO tp SELECT i, i % 17, i % 100 FROM generate_series(24001, 30000) i;
DELETE FROM tp WHERE id % 5 = 0;
-- 53100 where workers are free; a compaction that finds none runs alone and fails nowhere
SET sift.test_dsm_fail = 'compact_par_share';
SELECT pg_temp.state_of($$SELECT sift._test_f2_compact_racing('tp_i', 1, NULL, (SELECT array_agg(part_gen ORDER BY part_gen) FROM sift._test_f2_parts('tp_i', 1, NULL)), 0, false, false, 2)$$)
	IN ('53100', 'ok') AS failed_after_shares;
SET sift.test_dsm_fail = 'compact_par_join';
SELECT pg_temp.state_of($$SELECT sift._test_f2_compact_racing('tp_i', 1, NULL, (SELECT array_agg(part_gen ORDER BY part_gen) FROM sift._test_f2_parts('tp_i', 1, NULL)), 0, false, false, 2)$$)
	IN ('53100', 'ok') AS failed_before_join;
RESET sift.test_dsm_fail;
VACUUM tp;
SELECT count(*) AS problems FROM sift.check('tp_i', true);
SELECT count(*) FROM tp WHERE id > 0;

DROP TABLE tm, tp;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
