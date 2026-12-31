-- An error while a session reads the keys that others wrote must not make it miss one of them later: it reads them again.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
\set VERBOSITY terse

CREATE FUNCTION public.checked_key(k int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$
BEGIN
	IF k = current_setting('test.refused_key', true)::int THEN
		RAISE EXCEPTION 'key % is refused', k;
	END IF;
	RETURN k;
END $$;
CREATE TABLE items (k int, v text);
CREATE UNIQUE INDEX items_key ON items USING sift_col (public.checked_key(k));
INSERT INTO items SELECT g, 'first' FROM generate_series(1, 20) g;
INSERT INTO items VALUES (21, 'first');

\c -
SET client_min_messages = warning;
SET sift.async_maintenance = off;
\set VERBOSITY terse
SET test.refused_key = '5';
INSERT INTO items VALUES (22, 'second');
SET test.refused_key = '-1';
INSERT INTO items VALUES (5, 'second');
INSERT INTO items VALUES (20, 'second');
INSERT INTO items VALUES (21, 'second');
INSERT INTO items VALUES (22, 'second');
SELECT count(*) AS rows, count(DISTINCT k) AS keys FROM items;
SELECT count(*) AS damaged FROM sift.check('items_key', heapallindexed => true);

DROP TABLE items;
DROP FUNCTION public.checked_key(int);
DROP EXTENSION pg_sift_test, pg_sift;
