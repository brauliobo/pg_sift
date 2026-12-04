# Two scans of one part in one backend share its pin: a cursor that has read into the part, and a statement run between two of its fetches after another session's DELETE
# wrote a new deletion vector for the part. The statement reloads the vector of the shared pin; the vector the cursor still reads stays alive until the cursor lets go of the pin,
# so the cursor returns the rows of its snapshot (the same as the heap twin), and the statement those of its own.
# requires: tam

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_gdv (id int NOT NULL, v int NOT NULL) USING sift_table;
	CREATE TABLE iso_gdv_h (id int NOT NULL, v int NOT NULL);
	INSERT INTO iso_gdv SELECT g, g * 3 FROM generate_series(1, 30000) g;
	INSERT INTO iso_gdv_h SELECT * FROM iso_gdv;
	CREATE FUNCTION iso_gdv_fetch(name text, n int) RETURNS text LANGUAGE plpgsql AS $$
	DECLARE c refcursor := name; r record; got int := 0; total bigint := 0;
	BEGIN
		FOR i IN 1..n LOOP
			FETCH c INTO r;
			EXIT WHEN NOT FOUND;
			got := got + 1;
			total := total + r.v;
		END LOOP;
		RETURN got || ' rows, sum ' || total;
	END $$;
}

setup
{
	VACUUM ANALYZE iso_gdv;
}

setup
{
	DELETE FROM iso_gdv WHERE id % 7 = 0;
	DELETE FROM iso_gdv_h WHERE id % 7 = 0;
}

teardown
{
	DROP TABLE iso_gdv, iso_gdv_h;
	DROP FUNCTION iso_gdv_fetch(text, int);
}

session r
setup		{
	SET max_parallel_workers_per_gather = 0;
	SET sift.enable_agg = off;
	SET enable_indexscan = off;
	SET enable_bitmapscan = off;
}
step rbegin	{
	BEGIN;
	DECLARE c NO SCROLL CURSOR FOR SELECT id, v FROM iso_gdv;
	DECLARE ch NO SCROLL CURSOR FOR SELECT id, v FROM iso_gdv_h;
	SELECT iso_gdv_fetch('c', 100) AS sift, iso_gdv_fetch('ch', 100) AS heap;
}
step rcount	{
	SELECT count(*), sum(v) FROM iso_gdv;
	SELECT count(*), sum(v) FROM iso_gdv_h;
}
step rrest	{ SELECT iso_gdv_fetch('c', 1000000) AS sift, iso_gdv_fetch('ch', 1000000) AS heap; }
step rcommit	{ COMMIT; }

session w
step wdelete	{
	DELETE FROM iso_gdv WHERE id % 7 = 1;
	DELETE FROM iso_gdv_h WHERE id % 7 = 1;
}

permutation rbegin wdelete rcount rrest rcommit
