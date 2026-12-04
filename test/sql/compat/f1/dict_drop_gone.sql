-- The dictionaries a backend keeps for the segments of a Format 1 table go once the table is dropped or rewritten: the next read of another table looks the kept relation files
-- up, which takes the invalidations of the drops (many of them, in the transaction of the read), and drops the entries of the files that belong to no relation any more while the
-- entries of the live table stay and answer its reads.
SET sift.test_create_format1 = on;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
CREATE FUNCTION dict_ctx() RETURNS bigint LANGUAGE sql AS $$
	SELECT count(*) FROM pg_backend_memory_contexts WHERE name LIKE 'sift cache segment%' $$;
CREATE FUNCTION dict_fill(rel regclass) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE format('SELECT count(*) FILTER (WHERE c = ''c3'') || '':'' || count(*) FILTER (WHERE s LIKE ''ab%%'') FROM %s', rel) INTO r;
	RETURN r;
END $$;
DO $$
BEGIN
	FOR t IN 1..4 LOOP
		EXECUTE format('CREATE TABLE dg%s (id int, s text, c text) USING sift_table', t);
		EXECUTE format('INSERT INTO dg%s SELECT i, md5((i * %s)::text), ''c'' || i %% 7 FROM generate_series(1, 20000) i', t, t);
	END LOOP;
END $$;
SELECT count(*) AS maintained FROM unnest(ARRAY['dg1', 'dg2', 'dg3', 'dg4']) t, LATERAL sift.table_maintain(t::regclass);
SELECT dict_fill('dg1') AS dg1, dict_fill('dg2') AS dg2, dict_fill('dg3') AS dg3, dict_fill('dg4') AS dg4;
SELECT dict_ctx() > 0 AS kept;
CREATE TEMP TABLE before AS SELECT dict_ctx() AS n;

BEGIN;
DROP TABLE dg2;
TRUNCATE dg3;
DO $$ BEGIN FOR i IN 1..200 LOOP EXECUTE format('CREATE TEMP TABLE dg_churn%s (a int) ON COMMIT DROP', i); END LOOP; END $$;
DROP TABLE dg4;
SELECT dict_fill('dg1') AS dg1;
COMMIT;
SELECT dict_fill('dg1') AS dg1, dict_fill('dg3') AS dg3;
SELECT dict_ctx() < (SELECT n FROM before) AS dropped_went;

DROP TABLE dg1, dg3;
DROP FUNCTION dict_fill(regclass), dict_ctx();
