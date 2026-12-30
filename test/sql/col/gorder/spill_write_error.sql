-- An index build that cannot write its sort files fails with the error of the write, and the same build succeeds once it can write them.
CREATE EXTENSION pg_sift_test CASCADE;
-- Format 1: the sorted key blocks and their sort files are Format 1.
SET sift.test_create_format1 = on;
SET client_min_messages = warning;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;

CREATE TABLE t (id int, k bigint, s text) WITH (autovacuum_enabled = false);
INSERT INTO t SELECT i, (i::bigint * 7919) % 20011, 's' || (i * 31) % 997 FROM generate_series(1, 20000) i;
VACUUM (FREEZE) t;
CREATE FUNCTION build() RETURNS text LANGUAGE plpgsql AS $$
BEGIN
	CREATE INDEX t_c ON t USING sift_col (id, k, s) WITH (key_cut = 'off', order_array_columns = 'k, s');
	RETURN 'built';
EXCEPTION WHEN configuration_limit_exceeded THEN
	RETURN 'failed: temporary file limit';
END $$;

-- 64 entries in memory: every sort writes files
SET sift.test_limits = 'eset_rows=64';
SET temp_file_limit = 0;
SELECT build() AS without_temp_files;
RESET temp_file_limit;
SELECT build() AS with_temp_files;
SELECT count(*) AS entries, count(DISTINCT tid) AS row_addresses FROM sift._test_col_gorder('t_c', 1);

DROP TABLE t;
DROP FUNCTION build;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
