-- The chained directory two levels deep (leaves of 3 entries, roots of 8 references): edits of it read, rewrite and free the chain again and again and keep it whole, and a
-- root whose entry count is less than its interior pages hold (SiftChainRootData.nsegs: 4 bytes into the page data) is refused as damage (XX002) before its references
-- are copied past the room the count gave them.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = on;
SET sift.test_dir_flat_max = 4;
SET sift.test_dir_leaf_max = 3;
SET sift.test_dir_root_max = 8;
CREATE TABLE dc (v int);
CREATE INDEX dc_idx ON dc USING sift_store_test (v);
SELECT sift._test_dir_edit('dc_idx', 'ins', 0, 40) > 0 AS forty_entries;
SELECT chained, nsegs FROM sift._test_dir_info('dc_idx');

-- edits that rewrite the chain: each reads it, lays it out again and frees the pages it replaced
SELECT count(sift._test_dir_edit('dc_idx', CASE WHEN g % 2 = 0 THEN 'ins' ELSE 'del' END, g % 30, 2)) AS edits FROM generate_series(1, 60) g;
SELECT chained, nsegs FROM sift._test_dir_info('dc_idx');
SELECT count(*) AS listed FROM sift._test_dir_list('dc_idx');
SELECT sift._test_dir_check('dc_idx') IS NOT NULL AS checks;

-- the root says 1 entry; a new session reads the chain from its pages
SELECT top_chain_block AS root FROM sift._test_dir_info('dc_idx') \gset
SELECT sift._test_poke('dc_idx', :root, 24 + 4, 1, 4);
\c
SET client_min_messages = warning;
CREATE FUNCTION pg_temp.fails(stmt text) RETURNS text LANGUAGE plpgsql AS
$$ DECLARE d text; BEGIN EXECUTE stmt; RETURN 'ok'; EXCEPTION WHEN OTHERS THEN GET STACKED DIAGNOSTICS d = PG_EXCEPTION_DETAIL; RETURN SQLSTATE || ': ' || regexp_replace(d, '\d+', 'N', 'g'); END $$;
SELECT pg_temp.fails('SELECT count(*) FROM sift._test_dir_list(''dc_idx'')') AS root_count_short;
DROP TABLE dc;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
