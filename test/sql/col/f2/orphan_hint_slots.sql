-- A failed writer asks for a sweep of its index in a small shared table. An index that is dropped, or whose creation is rolled back, gives its place in the table back:
-- many of them never fill it, and an index that was swept clean before stays so.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
CREATE FUNCTION _swept_current(regclass) RETURNS bool
	AS 'pg_sift', 'sift_test_f2_swept_current' LANGUAGE C STRICT;

CREATE TABLE items (id int, amount int) WITH (autovacuum_enabled = false);
INSERT INTO items VALUES (1, 1);
CREATE INDEX items_clean ON items USING sift_col (id, amount);
SELECT _swept_current('items_clean') AS clean;

CREATE PROCEDURE drop_after_failure(times int) LANGUAGE plpgsql AS $$
BEGIN
	FOR i IN 1..times LOOP
		CREATE INDEX items_short ON items USING sift_col (id);
		COMMIT;
		BEGIN
			PERFORM sift._test_f2_alloc('items_short', 1);
			RAISE division_by_zero;
		EXCEPTION WHEN division_by_zero THEN NULL;
		END;
		DROP INDEX items_short;
		COMMIT;
	END LOOP;
END $$;
CALL drop_after_failure(300);
SELECT _swept_current('items_clean') AS clean_after_drops;

CREATE PROCEDURE fail_creation(times int) LANGUAGE plpgsql AS $$
BEGIN
	FOR i IN 1..times LOOP
		BEGIN
			CREATE INDEX items_short ON items USING sift_col (id);
			PERFORM sift._test_f2_alloc('items_short', 1);
			RAISE division_by_zero;
		EXCEPTION WHEN division_by_zero THEN NULL;
		END;
		COMMIT;
	END LOOP;
END $$;
CALL fail_creation(300);
SELECT _swept_current('items_clean') AS clean_after_failed_creations;

DROP TABLE items;
DROP PROCEDURE drop_after_failure(int), fail_creation(int);
DROP FUNCTION _swept_current(regclass);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
