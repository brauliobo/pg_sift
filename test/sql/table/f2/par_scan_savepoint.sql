-- The units a parallel scan of a sift_table takes when its size is estimated stay until the scan is set up: a subtransaction that aborts in between gives back its own, and those of the
-- statement around it are still there to set up its scan; none is left in the transaction.
SET sift.test_create_format1 = off;
CREATE FUNCTION pg_temp.par_scan(regclass, text) RETURNS bigint AS 'pg_sift', 'sift_test_tbl_par_scan' LANGUAGE C STRICT;
CREATE FUNCTION pg_temp.images() RETURNS bigint LANGUAGE sql AS $$ SELECT count(*) FROM pg_backend_memory_contexts WHERE name = 'sift table parallel scan units' $$;
CREATE TABLE par_rows (id int, v int) USING sift_table;
INSERT INTO par_rows SELECT i, i % 7 FROM generate_series(1, 20000) i;
VACUUM (FREEZE) par_rows;

BEGIN;
SELECT pg_temp.par_scan('par_rows', 'estimate') > 0 AS outer_estimated;
DO $$
BEGIN
	FOR i IN 1..20 LOOP
		BEGIN
			PERFORM pg_temp.par_scan('par_rows', 'estimate');
			RAISE EXCEPTION 'abort';
		EXCEPTION WHEN raise_exception THEN
		END;
	END LOOP;
END $$;
SAVEPOINT s;
SELECT pg_temp.par_scan('par_rows', 'estimate') > 0 AS sub_estimated;
ROLLBACK TO SAVEPOINT s;
SELECT pg_temp.images() AS images_after_aborts;
SELECT pg_temp.par_scan('par_rows', 'initialize') > 0 AS outer_initialized;
SELECT pg_temp.images() AS images_after_setup;
SAVEPOINT r;
SELECT pg_temp.par_scan('par_rows', 'estimate') > 0 AS released_estimated;
RELEASE SAVEPOINT r;
SELECT pg_temp.par_scan('par_rows', 'initialize') > 0 AS released_initialized;
SELECT pg_temp.images() AS images_left;
COMMIT;

SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET max_parallel_workers_per_gather = 2;
BEGIN;
SAVEPOINT q;
SELECT count(*), sum(v) FROM par_rows;
ROLLBACK TO SAVEPOINT q;
SELECT count(*), sum(v) FROM par_rows;
SELECT pg_temp.images() AS images_after_queries;
COMMIT;
DROP TABLE par_rows;
