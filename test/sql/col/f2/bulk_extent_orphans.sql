-- A bulk extent is taken at the end of the file under Block 0 and then the extension lock (the order of every writer that extends the file under Block 0). An extension that fails
-- after the file grew and before the high-water mark moved (sift.test_dsm_fail names bulk_extent) leaves blocks past the mark: the next bulk extent starts at the end of the file and
-- tells the orphan sweep of the blocks it steps over, so the next VACUUM frees them and the index has no block that nothing names.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse
CREATE FUNCTION pg_temp.state_of(stmt text) RETURNS text LANGUAGE plpgsql AS
$$ BEGIN EXECUTE stmt; RETURN 'ok'; EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE; END $$;

CREATE TABLE be (id int, v int) WITH (autovacuum_enabled = false);
CREATE INDEX be_i ON be USING sift_col (id, v) WITH (compression = 'none');
INSERT INTO be SELECT g, g FROM generate_series(1, 1000) g;
SELECT sift.col_maintain('be_i');
SELECT high_water AS hw0 FROM sift._test_f2_meta('be_i') \gset
SELECT sift._test_f2_bulk_extent('be_i', 16) = :hw0 AS taken_at_high_water;
SELECT high_water AS hw1, pg_relation_size('be_i') / current_setting('block_size')::int AS eof1 FROM sift._test_f2_meta('be_i') \gset
SET sift.test_dsm_fail = 'bulk_extent';
SELECT pg_temp.state_of($$SELECT sift._test_f2_bulk_extent('be_i', 16)$$) AS failed_extension;
RESET sift.test_dsm_fail;
SELECT high_water = :hw1 AS mark_kept, pg_relation_size('be_i') / current_setting('block_size')::int - :eof1 AS blocks_past_mark FROM sift._test_f2_meta('be_i');
SELECT sift._test_f2_bulk_extent('be_i', 16) - :hw1 AS next_extent_steps_over;
VACUUM be;
SELECT count(*) AS problems FROM sift.check('be_i', true);
SELECT count(*) FROM be WHERE id > 0;

DROP TABLE be;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
