-- The binding reuse and the shared payload scan of a three-arm stored rollup do not depend on
-- which runs first: after each successful statistics reset, both orders match the counts the
-- single-check tests agg/preagg_binding_reuse and agg/shared_scan_compatible_arms see cold.
\i test/common/sql/agg/preagg/shared_rollup.sql

SELECT pg_temp.rollup_parity() AS rollup_parity;

CREATE TEMP TABLE rollup_plan (j text);

-- reuse, then scan
SELECT * FROM pg_temp.rollup_reset();
SELECT * FROM pg_temp.rollup_reuse();
SELECT * FROM pg_temp.rollup_reset();
SELECT * FROM pg_temp.rollup_scan();

-- scan, then reuse
SELECT * FROM pg_temp.rollup_reset();
SELECT * FROM pg_temp.rollup_scan();
SELECT * FROM pg_temp.rollup_reset();
SELECT * FROM pg_temp.rollup_reuse();

SELECT pg_temp.rollup_parity() AS rollup_parity;

RESET sift.test_limits;
DROP TABLE rollup_plan;
DROP TABLE rollup_facts;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
