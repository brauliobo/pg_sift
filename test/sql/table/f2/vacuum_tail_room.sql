\pset format unaligned
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET maintenance_work_mem = '16MB';
SET max_parallel_maintenance_workers = 0;

CREATE TABLE tail_heap AS
SELECT i::bigint AS id, i % 64 AS grp, timestamptz '2024-01-01' + i * interval '1 second' AS ts, i * 3 AS v1,
	(hashint4(i) & 1023)::bigint AS v2, ((hashint4(i + 1) & 65535) / 100.0)::numeric(10,2) AS amount, (hashint4(i + 2) & 4095) * 0.25 AS score,
	'cat_' || i % 16 AS cat, 'txt_' || (hashint4(i + 3) & 255) AS txt, jsonb_build_object('k', i % 8, 'flag', i % 3 = 0) AS doc,
	'w' || i % 50 || ' w' || (hashint4(i + 4) & 127) AS body
FROM generate_series(1, 16384) i;
CREATE TABLE tail_table (LIKE tail_heap) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO tail_table SELECT * FROM tail_heap;
VACUUM tail_table;
\o /dev/null
SELECT sift.maintain('tail_table');
\o

DELETE FROM tail_heap WHERE id % 2 = 0;
DELETE FROM tail_table WHERE id % 2 = 0;
VACUUM tail_table;
\o /dev/null
SELECT sift.maintain('tail_table');
\o

SELECT pg_table_size('tail_table') <= 16 * 16384 AS shrank;
SELECT count(*) AS differences
FROM ((TABLE tail_table EXCEPT ALL TABLE tail_heap) UNION ALL (TABLE tail_heap EXCEPT ALL TABLE tail_table)) d;
SELECT count(*) AS issues FROM sift.check('tail_table', true);

DROP TABLE tail_table, tail_heap;
RESET max_parallel_maintenance_workers;
RESET maintenance_work_mem;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
DROP EXTENSION pg_sift_test, pg_sift;
