-- A worker merge of neighbouring partitions reclaims the structural pages it retires once no reader holds them: nothing comes after the last step to do it.
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
CREATE TABLE facts (id bigint, v int);
CREATE INDEX facts_col ON facts USING sift_col (id, v) WITH (key_order = 'id');
SELECT sift._test_f2_split_many('facts_col', 1, NULL, 7, 256) AS splits;
INSERT INTO facts SELECT i, i FROM generate_series(0, 2047) i;
SELECT (sift._test_f2_claim_route('facts_col', 1, 0, NULL))[1] AS slab_flush_step;
SELECT sift._test_f2_reclaim('facts_col') > 0 AS flush_retired;
SELECT struct_pending_blocks AS pending_before FROM sift.status('facts_col');
-- 7: SIFT_MK_MERGE_PART
SELECT (sift._test_f2_claim_route('facts_col', 7, 0, NULL))[1] AS merge_step;
SELECT count(*) AS partitions FROM sift._test_f2_partitions('facts_col');
SELECT struct_pending_blocks AS pending_after FROM sift.status('facts_col');
SELECT count(*) AS check_errors FROM sift.check('facts_col', true);
SELECT count(*) = 2048 AND sum(v) = 2096128 AS same_rows FROM facts WHERE id >= 0;
DROP TABLE facts;
DROP EXTENSION pg_sift_test, pg_sift;
