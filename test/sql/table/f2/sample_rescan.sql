-- TABLESAMPLE under a rescan: a sample scan of a sift_table that the executor scans again for each outer row (a correlated subquery, the inner side of a nested loop) draws its blocks
-- again from the view of the new scan, the blocks of the one before going with it, and every rescan returns the rows of the first (R2-B4-06).
SET sift.test_create_format1 = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE srs (id int, v int) USING sift_table;
INSERT INTO srs SELECT g, g FROM generate_series(1, 50000) g;
DELETE FROM srs WHERE id % 7 = 0;
CREATE TEMP TABLE srs_direct AS SELECT (SELECT count(*) FROM srs TABLESAMPLE SYSTEM (50) REPEATABLE (1)) AS sys, (SELECT count(*) FROM srs TABLESAMPLE BERNOULLI (50) REPEATABLE (1)) AS ber;
SELECT k, (SELECT count(*) FROM srs TABLESAMPLE SYSTEM (50) REPEATABLE (1) WHERE v > k * 0) = (SELECT sys FROM srs_direct) AS system_same,
	   (SELECT count(*) FROM srs TABLESAMPLE BERNOULLI (50) REPEATABLE (1) WHERE v > k * 0) = (SELECT ber FROM srs_direct) AS bernoulli_same
FROM generate_series(1, 4) k;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_material = off;
SELECT count(*) AS joined FROM generate_series(1, 3) k JOIN LATERAL (SELECT id FROM srs TABLESAMPLE SYSTEM (100) WHERE srs.v % 3 = k - 1) s ON true;
RESET enable_hashjoin;
RESET enable_mergejoin;
RESET enable_material;

DROP TABLE srs;
