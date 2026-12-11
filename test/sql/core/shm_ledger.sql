CREATE EXTENSION pg_sift_test CASCADE;
SELECT set_config('sift.shared_cache_kb', ((sift._test_shm_total() + 1023) / 1024 + 4096)::text, false) IS NOT NULL AS budget_above_base;
CREATE TEMP TABLE base AS SELECT sift._test_shm_pool_used(2) AS leaf, sift._test_shm_total() AS total;
CREATE FUNCTION pg_temp.held() RETURNS bigint LANGUAGE sql AS
  $$ SELECT sift._test_shm_pool_used(2) - (SELECT leaf FROM base) $$;

BEGIN;
SELECT sift._test_shm_reserve(2, 4096) AS reserved;
SELECT pg_temp.held() = 65536 AS batch_drawn;
SELECT sift._test_shm_reserve(2, 4096) AS reserved;
SELECT pg_temp.held() = 65536 AS batch_reused;
COMMIT;
SELECT pg_temp.held() = 8192 AS credit_returned_on_commit;

BEGIN;
SELECT sift._test_shm_release(2, 8192);
SELECT pg_temp.held() = 8192 AS release_buffered;
ROLLBACK;
SELECT pg_temp.held() = 0 AS credit_returned_on_abort;

SELECT NOT sift._test_shm_reserve(2, 1000000) AS refuses_past_leaf_share \gset
SELECT sift._test_shm_reserve(2, 524288) AS reserves_within_leaf_share \gset
\echo :refuses_past_leaf_share :reserves_within_leaf_share
SELECT pg_temp.held() = 524288 AS charged_to_leaf;
SELECT set_config('sift.shared_cache_kb', (sift._test_shm_total() / 1024 + 64)::text, false) IS NOT NULL AS limit_just_over_what_is_held;
SELECT NOT sift._test_shm_reserve(1, 100000) AS refuses_past_total;
SELECT sift._test_shm_release(2, 524288);
SELECT sift._test_shm_total() = (SELECT total FROM base) AS all_returned;
SELECT sift._test_shm_reserve(1, 100000) AS reserves_when_room_returns;
SELECT sift._test_shm_release(1, 100000);

SELECT sift._test_shm_reserve(3, 1);

DROP TABLE base;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
