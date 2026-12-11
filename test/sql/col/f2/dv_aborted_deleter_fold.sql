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

CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET maintenance_work_mem = '2MB';
SET max_parallel_maintenance_workers = 0;
\pset format unaligned

CREATE FUNCTION pg_temp.dv_counters() RETURNS bigint[] LANGUAGE C AS 'pg_sift', 'sift_test_f2_dv_counters';
CREATE FUNCTION pg_temp.parity(t regclass, OUT index_rows bigint, OUT heap_rows int, OUT same bool)
LANGUAGE plpgsql SET enable_indexscan = off SET enable_indexonlyscan = off AS $$
DECLARE
	q text := format('SELECT ARRAY(SELECT id FROM %s WHERE id > 0)', t);
	j jsonb;
	i int[];
	h int[];
BEGIN
	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_bitmapscan = on;
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
	SELECT (n->>'Actual Rows')::numeric INTO STRICT index_rows
	FROM jsonb_path_query(j, 'strict $.** ? (@."Node Type" == "Bitmap Index Scan")') n;
	EXECUTE q INTO i;
	SET LOCAL enable_seqscan = on;
	SET LOCAL enable_bitmapscan = off;
	EXECUTE q INTO h;
	heap_rows := cardinality(h);
	same := NOT EXISTS (SELECT unnest(i) EXCEPT ALL SELECT unnest(h))
	    AND NOT EXISTS (SELECT unnest(h) EXCEPT ALL SELECT unnest(i));
END $$;

CREATE TABLE tail_small (id int);
CREATE TABLE tail_large (id int);
INSERT INTO tail_small SELECT generate_series(1, 4096);
INSERT INTO tail_large SELECT generate_series(1, 8192);
CREATE INDEX tail_small_idx ON tail_small USING sift_col (id) WITH (key_order = 'id', track_changes = 'ctid');
CREATE INDEX tail_large_idx ON tail_large USING sift_col (id) WITH (key_order = 'id', track_changes = 'ctid');

-- Seed one unsettled vector per part. VACUUM sends the untracked deletes to the unlocked bulk prepare.
DELETE FROM tail_small WHERE id <= 64;
DELETE FROM tail_large WHERE id <= 64;
SELECT * FROM pg_temp.parity('tail_small');
SELECT * FROM pg_temp.parity('tail_large');
ALTER INDEX tail_small_idx SET (track_changes = 'off');
ALTER INDEX tail_large_idx SET (track_changes = 'off');
SELECT pg_temp.dv_counters() AS seed \gset
DELETE FROM tail_small WHERE id BETWEEN 65 AND 1600;
VACUUM (INDEX_CLEANUP ON) tail_small;
SELECT c[1] AS walks, c[2] AS appended FROM pg_temp.dv_counters() c;
DELETE FROM tail_large WHERE id BETWEEN 65 AND 3136;
VACUUM (INDEX_CLEANUP ON) tail_large;
SELECT c[1] AS walks, c[2] AS appended FROM pg_temp.dv_counters() c;
SELECT * FROM pg_temp.parity('tail_small');
SELECT * FROM pg_temp.parity('tail_large');

SELECT i, c.done
FROM (VALUES ('tail_small_idx'::regclass), ('tail_large_idx'::regclass)) v(i), LATERAL sift._test_f2_compact(i, 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen) FROM sift._test_f2_parts(i, 1, NULL))) c;
SELECT * FROM pg_temp.parity('tail_small');
SELECT * FROM pg_temp.parity('tail_large');

DROP TABLE tail_small, tail_large;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
