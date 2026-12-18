\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET maintenance_work_mem = '64MB';
\set n 64
\set width 16
\set slice '1 year'
\ir test/common/sql/col/f2/lookup_batches.sql
SELECT 'source', count(*) = 1, sum(granules) = 64 FROM sift.parts('facts_col');
UPDATE links SET label = 'changed' WHERE id = 100;
SELECT 'publish', NOT busy, wal > 0 FROM pg_temp.refresh('totals', 10, 0);
SELECT 'current', pg_temp.derived_same(:'q'), pg_temp.derived_clean('totals');
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT 'idle', NOT more AND NOT busy, wal <= 8192 FROM pg_temp.refresh('totals', 10, 0);
SELECT 'no rebuild', base_granules_decoded = 0, payload_bytes_written = 0 FROM sift._test_f2_preagg_refresh_stats();
DROP TABLE facts, links, entities;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
