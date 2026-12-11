CREATE EXTENSION pg_sift_test CASCADE;
-- the manifest pool: the column pools are full once their fixed tables are made (a table takes its pool's share)
CREATE TEMP TABLE base AS SELECT sift._test_shm_pool_used(0) AS used, sift._test_shm_total() AS total,
	(SELECT limit_bytes FROM sift.shared_memory_pools() WHERE pool = 'manifest') AS share;
CREATE FUNCTION pg_temp.held() RETURNS bigint LANGUAGE sql AS
  $$ SELECT sift._test_shm_pool_used(0) - (SELECT used FROM base) $$;
SELECT share = pg_size_bytes(current_setting('sift.shared_cache_kb')) * 42 / 100 AS share_of_the_server_limit FROM base;
SET sift.shared_cache_kb = 1048576;

BEGIN;
SELECT sift._test_shm_reserve(0, 4096) AS reserved;
SELECT pg_temp.held() = 65536 AS batch_drawn;
SELECT sift._test_shm_reserve(0, 4096) AS reserved;
SELECT pg_temp.held() = 65536 AS batch_reused;
COMMIT;
SELECT pg_temp.held() = 8192 AS credit_returned_on_commit;

BEGIN;
SELECT sift._test_shm_release(0, 8192);
SELECT pg_temp.held() = 8192 AS release_buffered;
ROLLBACK;
SELECT pg_temp.held() = 0 AS credit_returned_on_abort;

SELECT NOT sift._test_shm_reserve(0, share + 1) AS refuses_past_share FROM base;
SELECT sift._test_shm_reserve(0, 524288) AS reserves_within_share;
SELECT pg_temp.held() = 524288 AS charged_to_manifest;
SELECT NOT sift._test_shm_reserve(0, share - 524288 + 1) AS refuses_past_what_is_held FROM base;
SELECT bool_and(used_bytes <= limit_bytes) AS every_pool_within_its_share FROM sift.shared_memory_pools();
SELECT sift._test_shm_release(0, 524288);
SELECT sift._test_shm_reserve(0, 100000) AS reserves_when_room_returns;
SELECT sift._test_shm_release(0, 100000);
SELECT pg_temp.held() <= 0 AND sift._test_shm_total() <= (SELECT total FROM base) AS all_returned;

SELECT sift._test_shm_reserve(3, 1);

DROP TABLE base;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
