-- The OFFSET of a generic plan goes into the Top-N scan, and the Limit above still raises the error of a negative one, also with a LIMIT 0 that never runs the scan.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE facts (id int, counter_a int);
INSERT INTO facts SELECT i, i % 97 FROM generate_series(1, 20000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, counter_a);
VACUUM ANALYZE facts;
SET plan_cache_mode = force_generic_plan;
PREPARE q(bigint, bigint) AS SELECT id FROM facts ORDER BY counter_a, id LIMIT $1 OFFSET $2;
EXPLAIN (COSTS OFF) EXECUTE q(0, -1);
EXECUTE q(0, -1);
EXECUTE q(2, -1);
EXECUTE q(2, 3);
EXECUTE q(0, 3);
EXECUTE q(2, NULL);
DEALLOCATE q;
RESET plan_cache_mode;
DROP TABLE facts;
