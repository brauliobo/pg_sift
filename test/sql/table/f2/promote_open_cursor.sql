-- sift.promote in a transaction whose cursor still reads the table: the cut of the end of the file that the maintenance ends with takes AccessExclusiveLock, which never conflicts with the
-- transaction's own locks, so the cursor's open scan is what tells it a reader of the older manifest is there. The pages that manifest names are not reused under the cursor, and its rows
-- are those of the sequential scan of the heap order.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
CREATE TABLE t (k int PRIMARY KEY, tenant int NOT NULL, amount int NOT NULL, pad int NOT NULL DEFAULT 0) PARTITION BY HASH (k);
CREATE TABLE t_p0 PARTITION OF t FOR VALUES WITH (MODULUS 3, REMAINDER 0) USING sift_table;
CREATE TABLE t_p1 PARTITION OF t FOR VALUES WITH (MODULUS 3, REMAINDER 1) USING sift_table;
CREATE TABLE t_p2 PARTITION OF t FOR VALUES WITH (MODULUS 3, REMAINDER 2) USING sift_table;
INSERT INTO t (k, tenant, amount) SELECT i, i % 10, i FROM generate_series(1, 5000) i;
VACUUM (FREEZE, ANALYZE) t;
UPDATE t SET pad = pad + 1 WHERE k BETWEEN 2979 AND 2984;
UPDATE t SET pad = pad + 1 WHERE k BETWEEN 2979 AND 2984;
SET sift.enable_scan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SET enable_indexonlyscan = off;
SET max_parallel_workers_per_gather = 0;

BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT count(*) FROM t WHERE tenant = 9;
DECLARE c SCROLL CURSOR FOR SELECT k, tenant, amount FROM t WHERE k BETWEEN 2970 AND 2990 ORDER BY k;
SELECT count(*) AS promoted FROM (SELECT sift.promote('t_p0') UNION ALL SELECT sift.promote('t_p1') UNION ALL SELECT sift.promote('t_p2')) p;
FETCH 3 IN c;
FETCH PRIOR IN c;
MOVE BACKWARD 3 IN c;
FETCH FORWARD 6 IN c;
COMMIT;
SELECT count(*), sum(pad) FROM t;

RESET ALL;
DROP TABLE t;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
