-- Tombstones that outgrow their memory go to temporary files of the transaction. The files stay
-- readable after the subtransaction that wrote them rolls back, and none is left open at commit,
-- which PostgreSQL would report with a warning.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.test_create_format1 = on;

CREATE TABLE f1_ts_sub (id bigint PRIMARY KEY, y bigint) USING sift_table;
INSERT INTO f1_ts_sub SELECT g, g % 500 FROM generate_series(1, 60000) g; -- 1.9 MB of tombstones
VACUUM (FREEZE, ANALYZE) f1_ts_sub;
SET sift.backend_cache_kb = 16;

BEGIN;
DELETE FROM f1_ts_sub WHERE id % 2 = 0;
SELECT count(*), sum(id) FROM f1_ts_sub;
SAVEPOINT s;
DELETE FROM f1_ts_sub WHERE id % 4 = 1;
SELECT count(*), sum(id) FROM f1_ts_sub;
ROLLBACK TO s;
SELECT count(*), sum(id) FROM f1_ts_sub;
DELETE FROM f1_ts_sub WHERE id % 4 = 3;
SELECT count(*), sum(id) FROM f1_ts_sub;
COMMIT;
SELECT count(*), sum(id) FROM f1_ts_sub;

VACUUM f1_ts_sub;
SELECT count(*), sum(id) FROM f1_ts_sub;

DROP TABLE f1_ts_sub;
RESET sift.backend_cache_kb;
RESET sift.test_create_format1;
