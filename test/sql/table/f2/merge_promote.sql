\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
SET sift.test_create_format1 = off;

CREATE TABLE facts (
	ref_id text PRIMARY KEY, tenant_id int NOT NULL, value_num int NOT NULL, counter_a int NOT NULL DEFAULT 0
) USING sift_table;
INSERT INTO facts (ref_id, tenant_id, value_num)
SELECT 'c' || i, i % 10, i FROM generate_series(1, 300) i;
ANALYZE facts;

\c -
SET client_min_messages = warning;
MERGE INTO facts USING generate_series(251, 551) AS src(i) ON facts.ref_id = 'c' || src.i
WHEN MATCHED AND src.i % 3 = 0 THEN DELETE
WHEN MATCHED THEN UPDATE SET value_num = facts.value_num + 833
WHEN NOT MATCHED THEN INSERT (ref_id, tenant_id, value_num) VALUES ('c' || src.i, src.i % 10, src.i)
\g
\g
\g
SELECT sift.promote('facts');

SET sift.enable_agg = off;
SET max_parallel_workers_per_gather = 0;
SET enable_bitmapscan = off;
SET enable_seqscan = off;
SELECT count(*), sum(value_num) FROM facts WHERE ref_id >= 'c';
SET enable_seqscan = on;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET sift.enable_scan = off;
SELECT count(*), sum(value_num) FROM facts WHERE ref_id >= 'c';

DROP TABLE facts;
DROP EXTENSION pg_sift;
