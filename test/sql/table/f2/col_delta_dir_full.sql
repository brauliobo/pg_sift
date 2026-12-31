-- An UPDATE keeps all its new values when the page of the directory that names the pages of column changes is full: the changes then do not go on the last page, and none is lost.
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
CREATE EXTENSION IF NOT EXISTS pageinspect;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET client_min_messages = warning;

CREATE TABLE changed (id int PRIMARY KEY, step int NOT NULL, note text) USING sift_table WITH (autovacuum_enabled = false);
-- 60000 rows: the directory notes the changes by ranges of 4096 rows, and 14 of them are needed for the last page to lack the range of the next statement when the directory is full
INSERT INTO changed SELECT g, 0, 'row ' || g FROM generate_series(1, 60000) g;
VACUUM (FREEZE) changed;
CREATE TABLE expected (LIKE changed INCLUDING ALL);
INSERT INTO expected SELECT * FROM changed;
CREATE TABLE lost (step int, updated bigint);

CREATE FUNCTION directory_pages() RETURNS bigint LANGUAGE sql AS $$
	SELECT count(*) FROM generate_series(0, pg_relation_size('changed') / 8192 - 1) n, get_raw_page('changed', n::int) page
	WHERE get_byte(page, 8176) + 256 * get_byte(page, 8177) = 47 $$;

-- each statement changes 60 rows of another range than the one before it, about two pages of changes
CREATE PROCEDURE change_rows(steps int) LANGUAGE plpgsql AS $$
DECLARE
	first int;
	target text;
BEGIN
	FOR k IN 1..steps LOOP
		first := k % 14 * 4096 + 1;
		FOREACH target IN ARRAY ARRAY['changed', 'expected'] LOOP
			EXECUTE format('UPDATE %I t SET step = $1, note = (SELECT string_agg(md5(concat_ws(''/'', t.id, $1, part)), '''') FROM generate_series(1, 6) part)
				WHERE id BETWEEN $2 AND $2 + 59', target) USING k, first;
		END LOOP;
		INSERT INTO lost SELECT k, count(*) FROM changed c JOIN expected e USING (id)
			WHERE id BETWEEN first AND first + 59 AND (c.step, c.note) IS DISTINCT FROM (e.step, e.note) HAVING count(*) > 0;
		COMMIT;
	END LOOP;
END $$;

CALL change_rows(170);
SELECT directory_pages() > 1 AS more_than_one_directory_page;
SELECT * FROM lost ORDER BY step;
SELECT count(*) AS differences FROM (SELECT * FROM changed EXCEPT SELECT * FROM expected) d;
VACUUM changed;
SELECT count(*) AS differences_after_vacuum FROM (SELECT * FROM changed EXCEPT SELECT * FROM expected) d;
SELECT * FROM sift.check('changed', true);

DROP TABLE changed, expected, lost;
DROP PROCEDURE change_rows(int);
DROP FUNCTION directory_pages();
DROP EXTENSION pageinspect;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
