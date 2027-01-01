-- Every maintenance step of a backend reads through the vacuum ring, not only its first one.
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
CREATE FUNCTION pg_temp.ring_used() RETURNS bool LANGUAGE c AS 'pg_sift', 'sift_test_maint_ring';
SELECT pg_temp.ring_used() AS first_step;
SELECT pg_temp.ring_used() AS second_step;
DROP FUNCTION pg_temp.ring_used();
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
