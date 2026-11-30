-- A DELETE of a Format 1 sift_table (the 5.x layout) keeps the scans of the superblocks it fetched from within work_mem: the memory it leaves in the backend does not follow the rows
-- of the table. This DELETE touches several superblocks; 64 kB leaves room for at most one cached point scan.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.test_create_format1 = on;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
CREATE TABLE tc USING sift_table AS SELECT i AS id, repeat('x', 400) AS pad FROM generate_series(1, 30000) i;
\c -
SET work_mem = '64kB';
DELETE FROM tc WHERE id % 3 = 0;
SELECT count(*) FILTER (WHERE name = 'sift_table group scan') <= 1 AS one_scan_kept,
       coalesce(sum(total_bytes), 0) < pg_size_bytes(current_setting('work_mem')) AS scans_within_budget
FROM pg_backend_memory_contexts WHERE name LIKE 'sift_table group %';
SELECT count(*), max(id) FROM tc;
DROP TABLE tc;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
