\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.test_limits = 'validation_words=4';
SET maintenance_work_mem = '1MB';
SET max_parallel_maintenance_workers = 0;

CREATE TABLE readings (id int, v int, pad text) WITH (autovacuum_enabled = false, fillfactor = 10, parallel_workers = 2);
ALTER TABLE readings ALTER COLUMN pad SET STORAGE PLAIN;
INSERT INTO readings SELECT i, i % 7, repeat('x', 400) FROM generate_series(1,257) i;
SELECT pg_relation_size('readings') = 257 * 8192 AS partial_word;
CREATE INDEX CONCURRENTLY readings_col ON readings USING sift_col (id,v) WITH (key_order = 'id');
SELECT sift_helpers.f2_same('SELECT id,v FROM readings WHERE id > 0', false) AS serial;

VACUUM (FREEZE) readings;
UPDATE readings SET pad = repeat('y',400) WHERE id IN (1,64,65,256,257);
INSERT INTO readings VALUES (258,8,'new'), (259,9,'new');
SET max_parallel_maintenance_workers = 2;
SET min_parallel_table_scan_size = 0;
REINDEX INDEX CONCURRENTLY readings_col;
SELECT sift_helpers.f2_same('SELECT id,v FROM readings WHERE id > 0', false) AS parallel,
       NOT EXISTS (SELECT FROM sift.check('readings_col',true)) AS clean;
DROP TABLE readings;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
