-- Three compatible rollup arms over a granule sift_preagg share one physical scan: one source
-- traversal, one payload read per granule with cache hits on the sibling arms, three stored arms,
-- and exact bidirectional EXCEPT ALL parity against sift.enable_agg = off.
\i test/common/sql/agg/preagg/shared_rollup.sql

SELECT pg_temp.rollup_parity() AS rollup_parity;
CREATE TEMP TABLE rollup_plan (j text);
SELECT * FROM pg_temp.rollup_reset();
SELECT * FROM pg_temp.rollup_scan();

RESET sift.test_limits;
DROP TABLE rollup_plan;
DROP TABLE rollup_facts;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
