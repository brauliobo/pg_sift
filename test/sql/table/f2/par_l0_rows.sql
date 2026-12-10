-- A parallel scan of a sift_table writes each L0 slab out before it lists units. When that flush does not land, the slab stays in the view and none of its rows are dropped.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.async_maintenance = off;

CREATE TABLE events (id int, n int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, i FROM generate_series(1, 100) i;

SET debug_parallel_query = regress;
SET max_parallel_workers_per_gather = 2;
SET parallel_leader_participation = on;
SET sift.test_dsm_fail = 'l0_slab_flush_skip';
SELECT count(*) = 100 AND sum(n) = 5050 AS parallel_keeps_l0 FROM events;
RESET sift.test_dsm_fail;
SELECT count(*) = 100 AND sum(n) = 5050 AS parallel_after_flush FROM events;
RESET debug_parallel_query;

DROP TABLE events;
DROP EXTENSION pg_sift;
