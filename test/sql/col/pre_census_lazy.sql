-- Sift plans a top-N walk, a point lookup and a grouped aggregate without folding the legacy pre-aggregate census or reading it from the shared ring.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET cpu_tuple_cost = 0.5;
SET sift.enable_agg = on;
CREATE TABLE pl (id int, cat int, ts timestamp, amt int) WITH (autovacuum_enabled = off);
INSERT INTO pl SELECT g, g % 7, timestamp '2026-01-01' + g * interval '1 minute', g % 100 FROM generate_series(1, 30000) g;
CREATE INDEX pl_idx ON pl USING sift_col (id, cat, ts, amt) WITH (order_array_columns = 'ts');
VACUUM (FREEZE, ANALYZE) pl;
CREATE VIEW pl_topn_plan AS
SELECT plan LIKE 'Limit%Custom Scan (Sift Top-N)%Index: pl_idx%Sort Key: ts%Row Bound: 5' AS topn_plan
FROM sift_helpers.plan_text('SELECT id FROM pl ORDER BY ts LIMIT 5') plan;
\connect
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET cpu_tuple_cost = 0.5;
SET sift.enable_agg = on;

-- plans that price no pre-aggregate answer
SELECT * FROM pl_topn_plan;
SET random_page_cost = 200;
EXPLAIN (COSTS OFF) SELECT id FROM pl WHERE id = 5;
RESET random_page_cost;
SELECT built, shared FROM sift._test_col_pre_folds();

-- A grouped aggregate also leaves the census untouched when replanned.
EXPLAIN (COSTS OFF) SELECT cat, count(*), sum(amt) FROM pl GROUP BY cat;
EXPLAIN (COSTS OFF) SELECT cat, count(*), sum(amt) FROM pl GROUP BY cat;
SELECT built, shared FROM sift._test_col_pre_folds();

-- A new backend also plans without a census.
\connect
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET cpu_tuple_cost = 0.5;
SET sift.enable_agg = on;
EXPLAIN (COSTS OFF) SELECT cat, count(*), sum(amt) FROM pl GROUP BY cat;
SELECT built, shared FROM sift._test_col_pre_folds();

-- Newly inserted rows do not make either plan fold the census.
INSERT INTO pl SELECT g, g % 7, timestamp '2026-01-01' + g * interval '1 minute', g % 100 FROM generate_series(30001, 40000) g;
VACUUM (FREEZE, ANALYZE) pl;
\connect
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET cpu_tuple_cost = 0.5;
SET sift.enable_agg = on;
SELECT * FROM pl_topn_plan;
SELECT built, shared FROM sift._test_col_pre_folds();
EXPLAIN (COSTS OFF) SELECT cat, count(*), sum(amt) FROM pl GROUP BY cat;
SELECT built, shared FROM sift._test_col_pre_folds();

DROP VIEW pl_topn_plan;
DROP TABLE pl;
DROP EXTENSION pg_sift_helpers, pg_sift_test, pg_sift CASCADE;
