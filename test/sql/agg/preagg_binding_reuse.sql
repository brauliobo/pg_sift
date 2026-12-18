-- A stored preaggregate binding is opened once and reused by the compatible arms of a rollup,
-- with exact bidirectional EXCEPT ALL parity against sift.enable_agg = off.
\i test/common/sql/agg/preagg/shared_rollup.sql

SELECT pg_temp.rollup_parity() AS rollup_parity;
SELECT * FROM pg_temp.rollup_reset();
SELECT * FROM pg_temp.rollup_reuse();

RESET sift.test_limits;
DROP TABLE rollup_facts;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
