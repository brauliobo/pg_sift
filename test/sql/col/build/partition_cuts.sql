-- A build that cuts the sorted rows into partitions, serial and with workers, puts each row once into the partition of its key
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/core/twins.sql
CREATE TABLE sorted_out (id int, k1 int, member int, val int, name text) WITH (autovacuum_enabled = false, parallel_workers = 2);
INSERT INTO sorted_out SELECT i, i % 8, i % 5003, i % 97, md5(i::text) FROM generate_series(1, 8000) i;
ANALYZE sorted_out;
SET min_parallel_table_scan_size = 0;
SET maintenance_work_mem = '1MB';
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64,par_build_rows=1';
CREATE FUNCTION built(workers int) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('max_parallel_maintenance_workers', workers::text, true);
	CREATE INDEX sorted_out_col ON sorted_out USING sift_col (id, k1, val, member, name) WITH (key_order = 'k1, id');
	PERFORM twin_sift(true);
	RETURN (SELECT format('%s rows in several parts: %s', sum(rows), count(*) > 1) FROM sift.parts('sorted_out_col')) || twin_answer('SELECT count(*), count(DISTINCT id), sum(val), sum(member) FROM sorted_out', true);
END $$;
SELECT built(0);
DROP INDEX sorted_out_col;
SELECT built(2);
SELECT count(*), count(DISTINCT id), sum(val), sum(member) FROM sorted_out;
DROP TABLE sorted_out;
DROP FUNCTION built(int);
DROP FUNCTION twin_name(text, text), twin_run(text, text[]), twin_changed(text[]), twin(text, bool, text[]), twin_answer(text, bool), twin_make(text, text, text), twin_sift(bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
