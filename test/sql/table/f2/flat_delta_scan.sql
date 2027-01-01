SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE flat_delta(id int PRIMARY KEY, v int) USING sift_table WITH (autovacuum_enabled = off);
INSERT INTO flat_delta SELECT i, i FROM generate_series(1, 32768) i;
VACUUM (FREEZE) flat_delta;
UPDATE flat_delta SET v = 0 WHERE id = 10;
SELECT count(*) AS matches FROM flat_delta WHERE v = 0 \gset
\echo :matches
DROP TABLE flat_delta;
