-- A dropped column has no type any more. A table and an index that still count it are read, written, merged and described as before, in both formats.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;

CREATE FUNCTION after_drop(format1 bool, indexed bool, OUT step text, OUT same boolean) RETURNS SETOF record LANGUAGE plpgsql AS $$
DECLARE
	q text := 'SELECT string_agg(r::text, '' '' ORDER BY r::text) FROM (SELECT kind, count(*), sum(n), min(label), max(amount) FROM %s GROUP BY kind) r';
	a text;
	b text;
BEGIN
	PERFORM set_config('sift.test_create_format1', format1::text, false);
	DROP TABLE IF EXISTS stored, plain;
	PERFORM set_config('default_table_access_method', CASE WHEN indexed THEN 'heap' ELSE 'sift_table' END, true);
	CREATE TABLE stored (id int, gone text, kind int, gone_number numeric(12,2), n int8, label text, amount numeric(12,2));
	PERFORM set_config('default_table_access_method', 'heap', true);
	CREATE TABLE plain (id int, kind int, n int8, label text, amount numeric(12,2));
	INSERT INTO stored SELECT i, 'g' || i, i % 5, i, i, 'l' || i % 7, i * 0.25 FROM generate_series(1, 4000) i;
	INSERT INTO plain SELECT id, kind, n, label, amount FROM stored;
	IF indexed THEN
		CREATE INDEX stored_c ON stored USING sift_col (id, kind, n, label, amount);
	END IF;
	ALTER TABLE stored DROP COLUMN gone, DROP COLUMN gone_number;
	FOREACH step IN ARRAY ARRAY['read', 'insert', 'update', 'delete', 'maintain', 'reindex', 'add a column'] LOOP
		CASE step
			WHEN 'insert' THEN INSERT INTO stored SELECT i, i % 5, i, 'new', i FROM generate_series(4001, 4100) i; INSERT INTO plain SELECT i, i % 5, i, 'new', i FROM generate_series(4001, 4100) i;
			WHEN 'update' THEN UPDATE stored SET amount = amount + 1 WHERE id % 9 = 0; UPDATE plain SET amount = amount + 1 WHERE id % 9 = 0;
			WHEN 'delete' THEN DELETE FROM stored WHERE id % 11 = 0; DELETE FROM plain WHERE id % 11 = 0;
			WHEN 'maintain' THEN IF indexed THEN PERFORM sift.maintain('stored_c'); ELSE PERFORM sift.table_maintain('stored'); END IF;
			WHEN 'reindex' THEN REINDEX TABLE stored;
			WHEN 'add a column' THEN ALTER TABLE stored ADD COLUMN extra text DEFAULT 'e'; ALTER TABLE plain ADD COLUMN extra text DEFAULT 'e';
			ELSE NULL;
		END CASE;
		EXECUTE format(q, 'stored') INTO a;
		EXECUTE format(q, 'plain') INTO b;
		same := a = b;
		RETURN NEXT;
	END LOOP;
END $$;
SELECT * FROM after_drop(format1 => false, indexed => false);
SELECT * FROM after_drop(format1 => true, indexed => false);
SELECT * FROM after_drop(format1 => false, indexed => true);
SELECT * FROM after_drop(format1 => true, indexed => true);

DROP TABLE stored, plain;
DROP FUNCTION after_drop;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
