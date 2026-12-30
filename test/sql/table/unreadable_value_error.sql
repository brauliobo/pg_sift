-- A value that cannot be read must fail the statement that needs it: one that went on would store an empty or a stale value in its place, or crash.
CREATE EXTENSION pg_sift_test CASCADE;
-- Format 1: its index build reads the heap values itself.
SET sift.test_create_format1 = on;
CREATE EXTENSION pg_surgery;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;

CREATE TABLE src (id int PRIMARY KEY, label text, amount numeric, raw bytea) WITH (autovacuum_enabled = false);
ALTER TABLE src ALTER label SET STORAGE EXTERNAL, ALTER amount SET STORAGE EXTERNAL, ALTER raw SET STORAGE EXTERNAL;
INSERT INTO src SELECT i, 'x', i, '\x00' FROM generate_series(1, 5) i;

-- one row whose value lives in the TOAST table, and then loses its chunks
CREATE FUNCTION break_toast(col text, val text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE t regclass; tids tid[];
BEGIN
	DROP INDEX IF EXISTS src_c;
	TRUNCATE src;
	EXECUTE format('INSERT INTO src (id, %I) SELECT 1, %s', col, val);
	SELECT reltoastrelid::regclass INTO t FROM pg_class WHERE oid = 'src'::regclass;
	EXECUTE format('SELECT array_agg(ctid) FROM %s', t) INTO tids;
	PERFORM heap_force_kill(t, tids);
END $$;

-- the outcome of a statement: failed, or how many rows it wrote
CREATE FUNCTION outcome(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	EXECUTE q;
	GET DIAGNOSTICS n = ROW_COUNT;
	RETURN 'stored ' || n || ' rows';
EXCEPTION WHEN data_corrupted OR internal_error THEN
	RETURN 'failed: value not readable';
END $$;

CREATE TABLE dst (id int, label text, amount numeric, raw bytea) USING sift_table;
CREATE TABLE cases (col text, val text);
INSERT INTO cases VALUES ('label', $$repeat('abcdefgh', 1000)$$), ('amount', $$repeat('7', 9000)::numeric$$), ('raw', $$decode(repeat('ab', 9000), 'hex')$$);

CREATE FUNCTION run_case(col text, val text, OUT inserted text, OUT indexed text) LANGUAGE plpgsql AS $$
BEGIN
	PERFORM break_toast(col, val);
	inserted := outcome(format('INSERT INTO dst (id, %1$I) SELECT id, %1$I FROM src', col));
	indexed := outcome(format('CREATE INDEX src_c ON src USING sift_col (id, %I)', col));
END $$;
SELECT col, (run_case(col, val)).* FROM cases ORDER BY col;
SELECT count(*) AS rows_stored FROM dst;
DROP TABLE dst, src, cases;
DROP FUNCTION run_case, outcome, break_toast;
DROP EXTENSION pg_surgery;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
