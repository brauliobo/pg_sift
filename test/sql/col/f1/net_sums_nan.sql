-- The sums VACUUM keeps net of the deleted rows verify clean when a float column holds a NaN, an infinity or none of them, and answer what the heap does
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = on;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE items (id int, k1 int, plain float8, one_nan float8, nans float8, neg_nan float4, inf float8) WITH (autovacuum_enabled = false);
INSERT INTO items SELECT i, i % 7, i, CASE WHEN i = 5 THEN 'NaN'::float8 ELSE i END, CASE WHEN i % 3 = 0 THEN 'NaN'::float8 ELSE i END, CASE WHEN i % 5 = 0 THEN '-NaN'::float4 ELSE i END,
	CASE WHEN i = 5 THEN 'Infinity'::float8 WHEN i = 6 THEN '-Infinity' ELSE i END FROM generate_series(1, 2000) i;
CREATE INDEX items_col ON items USING sift_col (id, k1, plain, one_nan, nans, neg_nan, inf);
DELETE FROM items WHERE id % 100 = 1;
VACUUM items;
SELECT sift.col_verify('items_col', true);
SELECT sift_helpers.agg_check('SELECT k1, count(*), sum(plain) AS a, sum(one_nan) AS b, max(nans) AS c, sum(neg_nan) AS d, min(inf) AS e, sum(inf) AS f FROM items GROUP BY k1', force => true, require_nonempty => true, scans_off => true) AS different;
DROP TABLE items;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
