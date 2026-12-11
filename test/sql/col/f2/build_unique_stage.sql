\set ECHO none
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
CREATE EXTENSION dblink;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.enable_agg = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 2;
SET min_parallel_table_scan_size = 0;
SET maintenance_work_mem = '1MB';
SET jit = off;

CREATE TABLE facts (id int, body text) WITH (parallel_workers = 2);
INSERT INTO facts
SELECT 1 + g * 7919 % 8192,
       (SELECT string_agg(md5((g * 16 + j)::text), '' ORDER BY j) FROM generate_series(1, 16) j)
FROM generate_series(0, 8191) g;
VACUUM (FREEZE, ANALYZE) facts;
CREATE UNIQUE INDEX facts_unique ON facts USING sift_col (id) INCLUDE (body) WITH (key_order = 'id');

SELECT 'parallel spill', workers_launched = 2, partitions > 1, spilled_slices > 0
FROM sift._test_build_stats();
SELECT 'narrow validation', validation_payload_bytes_decoded = 0,
       validation_temp_bytes BETWEEN 1 AND 32 * 8192, write_payload_rows = 8192
FROM sift._test_build_unique_stats();

\set parity_query 'SELECT id, body FROM facts WHERE id > 0'
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;
SELECT 'stock plan', sift_helpers.plan_text(:'parity_query') LIKE '%Seq Scan on facts%';
CREATE TEMP TABLE heap_rows AS :parity_query;
SET enable_seqscan = off;
SET enable_bitmapscan = on;
SELECT 'sift plan', sift_helpers.plan_text(:'parity_query') LIKE '%Bitmap Index Scan on facts_unique%';
CREATE TEMP TABLE index_rows AS :parity_query;
SELECT 'payload parity', sift_helpers.table_diff('heap_rows', 'index_rows') = 0;
RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_indexonlyscan;
RESET enable_bitmapscan;
DROP TABLE heap_rows, index_rows;
DROP INDEX facts_unique;

-- The original key is the first tuple; the duplicate is in a separate input run.
INSERT INTO facts SELECT id, body FROM facts WHERE id = 1;
CHECKPOINT;
SELECT pg_current_wal_insert_lsn() AS before_lsn \gset
\set VERBOSITY sqlstate
\set ON_ERROR_STOP off
CREATE UNIQUE INDEX facts_unique ON facts USING sift_col (id) INCLUDE (body) WITH (key_order = 'id');
\set ON_ERROR_STOP on
SELECT 'early rejection', :'SQLSTATE' = '23505', parts_written_before_error = 0, write_payload_rows = 0,
       pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'before_lsn') <= 131072
FROM sift._test_build_unique_stats();
SELECT 'stock rejection', sift_helpers.statement_outcome('CREATE UNIQUE INDEX ON facts (id)') LIKE '23505 %';
DELETE FROM facts WHERE id = 1;

-- Mixed sort directions, string keys and NULLs in the projected lane.
CREATE TABLE key_pairs (tenant_id int, label text, body text) WITH (parallel_workers = 2);
INSERT INTO key_pairs
SELECT id / 4, CASE WHEN id % 4 > 0 THEN chr(96 + id % 4) END, body FROM facts WHERE id BETWEEN 4 AND 4099;
VACUUM (FREEZE, ANALYZE) key_pairs;
CREATE UNIQUE INDEX key_pairs_unique ON key_pairs USING sift_col (tenant_id, label) INCLUDE (body)
    NULLS NOT DISTINCT WITH (key_order = 'tenant_id DESC, label ASC NULLS FIRST');
SELECT 'mixed keys', validation_payload_bytes_decoded = 0, write_payload_rows = 4096 FROM sift._test_build_unique_stats();
DROP INDEX key_pairs_unique;
INSERT INTO key_pairs SELECT * FROM key_pairs WHERE tenant_id = 1 AND label IS NULL;
\set ON_ERROR_STOP off
CREATE UNIQUE INDEX key_pairs_unique ON key_pairs USING sift_col (tenant_id, label) INCLUDE (body)
    NULLS NOT DISTINCT WITH (key_order = 'tenant_id DESC, label ASC NULLS FIRST');
\set ON_ERROR_STOP on
SELECT 'nulls not distinct', :'SQLSTATE' = '23505', parts_written_before_error = 0 FROM sift._test_build_unique_stats();
-- Preserve a deleted duplicate for an older snapshot, but exclude it from validation.
INSERT INTO key_pairs VALUES (1, 'a', 'retired');
SELECT dblink_connect('held', format('dbname=%I user=%I', current_database(), current_user)) = 'OK';
SELECT dblink_exec('held', 'BEGIN ISOLATION LEVEL REPEATABLE READ') = 'BEGIN';
SELECT n = 2 FROM dblink('held', 'SELECT count(*) FROM key_pairs WHERE tenant_id = 1 AND label = ''a''') AS t(n bigint);
DELETE FROM key_pairs WHERE body = 'retired';
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '4MB';
SET temp_file_limit = '0';
CREATE UNIQUE INDEX key_pairs_unique ON key_pairs USING sift_col (tenant_id, label) INCLUDE (body)
    WITH (key_order = 'tenant_id DESC, label ASC NULLS FIRST');
SELECT 'serial live selection', workers_launched = 0, ambuild_temp_bytes = 0, write_payload_rows = 4098
FROM sift._test_build_stats(), sift._test_build_unique_stats();

SELECT dblink_disconnect('held') = 'OK';
DROP TABLE facts, key_pairs;
DROP EXTENSION dblink, pg_sift_helpers, pg_sift_test, pg_sift;
