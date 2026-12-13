CREATE EXTENSION pg_sift_helpers;
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
SET sift.agg_force = on;
SET work_mem = '512kB';
SET hash_mem_multiplier = 1;

CREATE TABLE spill_order (id int, k numeric) WITH (autovacuum_enabled = false);
-- 80,000 keys fill the 64-position replay page at this hash budget.
INSERT INTO spill_order SELECT i, i FROM generate_series(1, 80000) i;
CREATE INDEX spill_order_col ON spill_order USING sift_col (id, k);
VACUUM (FREEZE, ANALYZE) spill_order;
-- Repeat all 80,000 keys at a second scale to check which representation survives replay.
INSERT INTO spill_order SELECT 80000 + i, i * 1.00 FROM generate_series(1, 80000) i;

WITH q AS (SELECT 'SELECT k, count(*) AS n FROM spill_order GROUP BY k' AS sql)
SELECT sift_helpers.plan_text(sql, true) ~ 'I/O and Memory: .* ([2-9]|[1-9][0-9]+) spills?' AS spilled,
       sift_helpers.agg_check_outcome(sql) AS parity
FROM q;

SELECT count(*) = 2 AND min(backend_visits) > 0 AND min(backend_visits) = max(backend_visits) AS index_pages_replayed
FROM sift._test_phases()
WHERE phase_id = 'agg.group.spill.replay' AND unit = 'count'
	AND resource_id IN ('index_page_read.visits', 'index_page_write.visits');

DROP TABLE spill_order;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift_helpers;
