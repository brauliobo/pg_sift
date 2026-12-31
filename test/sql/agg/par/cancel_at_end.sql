-- a cancel that arrives as a parallel aggregate ends waits for the end of its cleanup: the files of the work units leave the disk
SET client_min_messages = warning;
DROP SCHEMA IF EXISTS cancel_at_end CASCADE;
CREATE SCHEMA cancel_at_end;
SET search_path = cancel_at_end, public;
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE facts (id int, d date, v int) USING sift_table WITH (autovacuum_enabled = false);
DO $$ BEGIN PERFORM sift.table_set_option('facts', 'key_order', 'd,id'); PERFORM sift.table_set_option('facts', 'time_slice', '1 day'); END $$;
-- 8192 parts: their list outgrows the memory of the unit queue and goes to a file
INSERT INTO facts SELECT i, date '2001-01-01' + i, i % 97 FROM generate_series(1, 8192) i;
VACUUM (FREEZE, ANALYZE) facts;
SET sift.test_agg_par_min_rows = 0;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET work_mem = '1MB';
CREATE VIEW left_files AS SELECT count(*) FROM pg_ls_dir('base/pgsql_tmp', true, false) f WHERE f LIKE format('pgsql\_tmp%s.%%', pg_backend_pid());
SELECT sum(c) FROM (SELECT v, count(*) c FROM facts GROUP BY v OFFSET 0) s;
SELECT * FROM left_files;
-- HAVING is read after the last check for interrupts of the executor, so the cancel is pending as the plan ends
SELECT sum(c) FROM (SELECT v, count(*) c FROM facts GROUP BY v OFFSET 0) s HAVING NOT pg_cancel_backend(pg_backend_pid());
SELECT * FROM left_files;
DROP SCHEMA cancel_at_end CASCADE;
