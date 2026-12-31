-- Format major 2: damage that its page checksum does not see (sift._test_f2_poke_sealed seals the page again) is refused as damage (XX002), never followed: a link to the
-- invalid block number does not extend the file, a deletion vector of another granule count is not indexed by its granules, and a chain of pending deletes of a sift_table that
-- loops ends VACUUM instead of spinning in it. A file cut at its end by VACUUM with pages of the cut still in shared buffers grows again across checkpoints with the rows intact.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE FUNCTION pg_temp.fails(stmt text) RETURNS text LANGUAGE plpgsql AS
$$ DECLARE d text; BEGIN EXECUTE stmt; RETURN 'ok'; EXCEPTION WHEN OTHERS THEN GET STACKED DIAGNOSTICS d = PG_EXCEPTION_DETAIL; RETURN SQLSTATE || ': ' || regexp_replace(d, '\d+', 'N', 'g'); END $$;
CREATE FUNCTION pg_temp.last_page(rel regclass, page_type int) RETURNS int8 LANGUAGE sql AS
$$ SELECT b FROM generate_series(0, pg_relation_size(rel) / 8192 - 1) b, LATERAL sift._test_page(rel, b) p WHERE p.type = page_type ORDER BY p.gen DESC, b DESC LIMIT 1 $$;
CREATE TABLE ib (id int, amount int) WITH (autovacuum_enabled = false);
INSERT INTO ib SELECT i, i FROM generate_series(1, 2000) i;
CREATE TABLE dg (LIKE ib) WITH (autovacuum_enabled = false);
INSERT INTO dg SELECT * FROM ib;
CREATE INDEX ib_c ON ib USING sift_col (id, amount);
CREATE INDEX dg_c ON dg USING sift_col (id, amount);
VACUUM (FREEZE) ib, dg;
SET sift.enable_agg = on;
SET sift.agg_force = on;

-- the header block of the first part of the list (SiftPartDesc.header_blk: 12 bytes into the first descriptor, 32 into the list page data) names block 0xFFFFFFFF
SELECT pg_relation_size('ib_c') AS size_before \gset
SELECT sift._test_f2_poke_sealed('ib_c', pg_temp.last_page('ib_c', 33), 24 + 32 + 12, 4294967295, 4);
SELECT pg_temp.fails('SELECT count(*), sum(amount) FROM ib') AS invalid_block;
SELECT pg_relation_size('ib_c') - :size_before AS file_grown;

-- the deletion vector says it covers 7 granules, its part has 1 (SiftDvHeaderData.ngranules: 12 bytes into the page data)
SELECT sift._test_f2_delete('dg_c', part_id, NULL, 0, 0, 64, 1) FROM sift.parts('dg_c');
SELECT sift._test_f2_sweep('dg_c') AS sweep_frees_nothing_named;
SELECT sift._test_poke('dg_c', pg_temp.last_page('dg_c', 36), 24 + 12, 7, 4);
SELECT pg_temp.fails('SELECT count(*), sum(amount) FROM dg') AS dv_granules;

-- a part header whose page is sound names a section directory at byte 0 (SiftPartHeaderData.secdir_off: 92 bytes into the page data)
CREATE TABLE hd (LIKE ib) WITH (autovacuum_enabled = false);
INSERT INTO hd SELECT i, i FROM generate_series(1, 2000) i;
CREATE INDEX hd_c ON hd USING sift_col (id, amount);
VACUUM (FREEZE) hd;
SELECT sift._test_f2_poke_sealed('hd_c', pg_temp.last_page('hd_c', 34), 24 + 92, 0, 4);
SELECT pg_temp.fails('SELECT count(*), sum(amount) FROM hd') AS part_header;

-- the last page of the pending deletes of a sift_table links to itself (SiftPendDelPageData.next_blk: 12 bytes into the page data)
CREATE TABLE pl (id int, v int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO pl SELECT g, g FROM generate_series(1, 5) g;
INSERT INTO pl SELECT g, g FROM generate_series(6, 10) g;
DELETE FROM pl WHERE id = 3;
SELECT pg_temp.last_page('pl', 38) AS pend \gset
SELECT sift._test_f2_poke_sealed('pl', :pend, 24 + 12, :pend, 4);
\set VERBOSITY sqlstate
VACUUM pl;
\set VERBOSITY default

-- the tail of the file cut while its pages are in shared buffers, checkpointed, then grown again over the cut blocks
CREATE TABLE tg (id int, pad text) WITH (autovacuum_enabled = false);
CREATE INDEX tg_c ON tg USING sift_col (id, pad);
INSERT INTO tg SELECT i, md5(i::text) FROM generate_series(1, 20000) i;
INSERT INTO tg SELECT i, md5(i::text) FROM generate_series(20001, 40000) i;
INSERT INTO tg SELECT i, md5(i::text) FROM generate_series(40001, 60000) i;
SELECT pg_relation_size('tg_c') / 8192 AS full_blocks \gset
DELETE FROM tg WHERE id <= 40000;
VACUUM tg;
SELECT pg_current_xact_id() IS NOT NULL AS xid;
VACUUM tg;
SELECT pg_relation_size('tg_c') / 8192 < :full_blocks AS tail_cut;
CHECKPOINT;
INSERT INTO tg SELECT i, md5(i::text) FROM generate_series(60001, 100000) i;
CHECKPOINT;
SELECT sift._test_f2_check('tg_c') ~ '^parts=' AS consistent;
SELECT count(*) AS live, sum(id) AS ids FROM tg;
SET sift.enable_agg = off;
SELECT count(*) AS live, sum(id) AS ids FROM tg;

DROP TABLE ib, dg, hd, pl, tg;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
