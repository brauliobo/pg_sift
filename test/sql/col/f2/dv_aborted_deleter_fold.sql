-- A row whose delete a transaction rolled back, deleted again by a committed statement: the parallel read of the rolled back transaction put its deletes in the pending buffer, and the bulk
-- delete of the committed statement folds the buffer with its own records, so two deletes name the row. The record of the deleter that aborted deletes nothing: the committed delete marks the
-- row, which no snapshot sees after it, also once VACUUM (FREEZE) has sealed the part and the scan no longer asks the heap.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
CREATE TABLE t (k text PRIMARY KEY, tenant int NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false, fillfactor = 100);
INSERT INTO t SELECT 'c' || i, i % 10, i FROM generate_series(1, 20000) i;
CREATE INDEX t_c ON t USING sift_col (k, tenant, amount);
VACUUM (FREEZE, ANALYZE) t;
CREATE FUNCTION del_next(kk text) RETURNS int LANGUAGE plpgsql AS $$ BEGIN DELETE FROM t WHERE k = (SELECT min(k) FROM t WHERE k > kk); RETURN 0; END $$;
INSERT INTO t SELECT 'c' || i, i % 10, i FROM generate_series(40000000, 40000040) i;
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET sift.enable_col_scan = on;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET max_parallel_workers_per_gather = 2;

BEGIN ISOLATION LEVEL REPEATABLE READ;
DELETE FROM t WHERE k IN (SELECT 'c' || i FROM generate_series(5856, 20001, 31) i) AND del_next(k) = 0;
SELECT count(*) > 0 AS read FROM t;
UPDATE t SET amount = amount + 869 WHERE amount % 11 = 3;
SELECT count(*) > 0 AS read FROM t;
ROLLBACK;
UPDATE t SET tenant = (tenant + 7) % 10 WHERE tenant = 8;
VACUUM (FREEZE) t;

CREATE TEMP TABLE sift_rows AS SELECT tenant, count(*) n, sum(amount) s FROM t GROUP BY 1;
SET max_parallel_workers_per_gather = 0;
INSERT INTO sift_rows SELECT tenant, count(*), sum(amount) FROM t GROUP BY 1;
SET sift.enable_agg = off;
SELECT (SELECT array_agg(x ORDER BY x) FROM (SELECT tenant || ':' || n || ':' || s x FROM sift_rows) a)
	= (SELECT array_agg(x ORDER BY x) FROM (SELECT tenant || ':' || n || ':' || s x FROM (SELECT tenant, count(*) n, sum(amount) s FROM t GROUP BY 1 UNION ALL SELECT tenant, count(*), sum(amount) FROM t GROUP BY 1) g) b) AS same;
RESET ALL;
DROP TABLE sift_rows;
DROP TABLE t;
DROP FUNCTION del_next(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
