-- A bytea group key on a Format 2.0 sift_table: the table keeps the bytes of the value without their header, and the group key the scan gives
-- back is the bytea of those bytes (empty, one byte that reads as a long header, bytes that read as a huge length, 70 bytes), matching the base scan.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
\set VERBOSITY terse

CREATE TABLE pb (k bytea, v int) USING sift_table;
INSERT INTO pb SELECT (ARRAY[''::bytea, '\xff'::bytea, '\x00001000'::bytea, '\xdeadbeef'::bytea, decode(repeat('ab', 70), 'hex')])[1 + i % 5], i
FROM generate_series(1, 20000) i;
VACUUM pb;

CREATE FUNCTION pb_groups(agg boolean) RETURNS text LANGUAGE plpgsql AS $$
DECLARE groups text;
BEGIN
	PERFORM set_config('sift.enable_agg', agg::text, true);
	SELECT string_agg(format('%s:%s:%s', md5(k), c, s), ',' ORDER BY k) INTO groups FROM (SELECT k, count(*) c, sum(v) s FROM pb GROUP BY k) g;
	PERFORM set_config('sift.enable_agg', 'on', true);
	RETURN groups;
END $$;

SELECT pb_groups(true) = pb_groups(false) AS same_groups;
SELECT length(k), encode(substr(k, 1, 4), 'hex') AS head, count(*) FROM pb GROUP BY k ORDER BY 1, 2;

DROP TABLE pb;
DROP FUNCTION pb_groups(boolean);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
