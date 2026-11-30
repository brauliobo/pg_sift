CREATE EXTENSION pg_sift;
SET sift.test_create_format1 = off;
CREATE FUNCTION pg_temp.filter_pages(regclass, tid[], int) RETURNS bigint
AS 'pg_sift', 'sift_test_f2_filter_pages' LANGUAGE C STRICT;
CREATE TABLE filter_rows (id int) USING sift_table;
INSERT INTO filter_rows SELECT i FROM generate_series(1, 40000) i;
VACUUM (FREEZE) filter_rows;
DELETE FROM filter_rows WHERE id % 4 = 0;
SELECT pg_temp.filter_pages('filter_rows', ARRAY(SELECT DISTINCT split_part(ctid::text, ',', 1) || ',1)' FROM filter_rows LIMIT 16)::tid[], 1000)
	< 1048576 AS bounded;
DROP TABLE filter_rows;
DROP EXTENSION pg_sift;
