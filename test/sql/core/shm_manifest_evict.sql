-- T3-1: SHM manifest clock/LRU snapshot eviction under a tight manifest pool and fixed dictshm/leafshm ring budget accounting.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
-- holds all of the manifest pool but ROOM bytes, for every session (the limit is the server's): returns the bytes it holds
CREATE FUNCTION pg_temp.squeeze(room bigint) RETURNS bigint LANGUAGE sql AS $$
	SELECT CASE WHEN sift._test_shm_reserve(0, held) THEN held END
	FROM (SELECT limit_bytes - used_bytes - room AS held FROM sift.shared_memory_pools() WHERE pool = 'manifest') p
$$;

-- Populate dictshm and leafshm fixed rings via a sift_col index query.
SET sift.test_create_format1 = on;
SET sift.test_col_dict_shared = 1;
SET enable_seqscan = off;
CREATE TABLE ev_t (id int PRIMARY KEY, k int, label text);
INSERT INTO ev_t SELECT g, g % 40, 'item-' || md5((g % 300)::text) FROM generate_series(1, 10000) g;
CREATE INDEX ev_t_col ON ev_t USING sift_col (id, k, label);
ANALYZE ev_t;
SELECT count(*) FROM (SELECT label, count(*) FROM ev_t GROUP BY label) s;
SELECT count(*) FROM ev_t WHERE label = 'item-' || md5('42');

-- Fixed dictshm/leafshm rings must be accounted for in sift.shared_memory_pools().
SELECT bool_and(used_bytes > 0) AS fixed_rings_accounted
FROM sift.shared_memory_pools()
WHERE pool IN ('col_dict', 'col_leaf');

DROP TABLE ev_t;
RESET enable_seqscan;
RESET sift.test_col_dict_shared;
RESET sift.test_create_format1;

-- Evict earlier databases' blocks and snapshots. The fixed UNIQUE Bloom cache stays charged to the manifest pool.
SELECT coalesce(sum(mapped_bytes), 0) AS bloom_bytes FROM sift.shared_memory() WHERE name = 'sift_uniq_bloom' \gset
SELECT limit_bytes - :bloom_bytes AS room FROM sift.shared_memory_pools() WHERE pool = 'manifest' \gset
SELECT sift._test_shm_release(0, :room) WHERE sift._test_shm_reserve(0, :room) \gset

-- Leave 256 KiB for snapshots.
SELECT sift._test_shm_manifest_stat('evictions') AS evictions \gset
SELECT pg_temp.squeeze(256 * 1024) AS squeezed \gset

-- Publish 24 snapshots of 800 partitions (~32 KiB each = ~768 KiB > 256 KiB headroom).
SELECT count(*) FILTER (WHERE sift._test_shm_manifest_publish(rel::oid, 1, 800, true)) AS published
FROM generate_series(960000, 960023) AS rel;

SELECT sift._test_shm_manifest_stat('evictions') > :evictions AS evicted,
       sift._test_shm_manifest_stat('snap_bytes') <= 256 * 1024 AS bounded_bytes,
       sift._test_shm_manifest_stat('snaps_live') > 0 AS kept_working_set,
       sift._test_shm_manifest_stat('snaps_live') < 24 AS evicted_cold_snaps;

SELECT sift._test_shm_release(0, :squeezed);
-- Invalidate all 24 slots and confirm zero leaked snapshot bytes.
SELECT count(sift._test_shm_manifest_invalidate(rel::oid, false)) AS invalidated
FROM generate_series(960000, 960023) AS rel;

SELECT sift._test_shm_manifest_stat('snaps_live') AS snaps_left,
       sift._test_shm_manifest_stat('snap_bytes') AS bytes_left,
       sift._test_shm_pool_used(0) - :bloom_bytes AS pool_left;

\pset format unaligned
CREATE EXTENSION dblink;
SET sift.test_create_format1 = off;
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
CREATE TABLE ev_cross (id int, k int, label text) WITH (autovacuum_enabled = off);
INSERT INTO ev_cross SELECT g, g % 40, 'item-' || md5(g::text) FROM generate_series(1, 10000) g;
CREATE INDEX ev_cross_col ON ev_cross USING sift_col (id, k, label);
ANALYZE ev_cross;
SELECT count(*) FROM ev_cross WHERE label = 'item-' || md5('42');
SELECT used_bytes AS cache_bytes FROM sift.shared_memory() WHERE name = 'sift_shm_block_cache' \gset
SELECT :cache_bytes > 0 AS blocks_cached;

-- A fresh backend building a snapshot can evict blocks cached by this session.
SELECT dblink_connect('manifest', format('dbname=%s user=%s', current_database(), current_user));
SELECT pg_temp.squeeze(1024) AS squeezed \gset
SELECT published FROM dblink('manifest', 'SELECT sift._test_shm_manifest_publish(960024, 1, 128, true)') AS t(published bool);
SELECT used_bytes < :cache_bytes AS blocks_evicted FROM sift.shared_memory() WHERE name = 'sift_shm_block_cache';
SELECT dblink_disconnect('manifest');
SELECT sift._test_shm_release(0, :squeezed);
SELECT sift._test_shm_manifest_invalidate(960024, false);

-- Refilling the block cache can evict a cold snapshot from another session.
SELECT sift._test_shm_manifest_publish(960025, 1, 800, true) AS cold_published;
SELECT dblink_connect('blocks', format('dbname=%s user=%s', current_database(), current_user));
SELECT pg_temp.squeeze(1024) AS squeezed \gset
SELECT dblink_exec('blocks', 'SET max_parallel_workers_per_gather = 0; SET enable_seqscan = off');
SELECT counted FROM dblink('blocks', 'SELECT count(*) FROM ev_cross WHERE label = ''item-'' || md5(''42'')') AS t(counted bigint);
SELECT used_bytes >= :cache_bytes AS blocks_refilled FROM sift.shared_memory() WHERE name = 'sift_shm_block_cache';
SELECT sift._test_shm_manifest_read(960025, -1, 0) IS NULL AS cold_evicted;
SELECT dblink_disconnect('blocks');
SELECT sift._test_shm_release(0, :squeezed);
SELECT sift._test_shm_manifest_invalidate(960025, false);

DROP TABLE ev_cross;
DROP EXTENSION dblink;

-- A single reservation needs more cold snapshots than one eviction pass can select.
SELECT count(*) FILTER (WHERE sift._test_shm_manifest_publish(rel::oid, 1, 128, true)) AS retry_fixtures
FROM generate_series(960100, 960171) AS rel;
SELECT sift._test_shm_manifest_stat('snap_bytes') AS retry_bytes,
       sift._test_shm_manifest_stat('evictions') AS retry_evictions \gset
SELECT pg_temp.squeeze(1024) AS squeezed \gset
SELECT sift._test_shm_reserve(0, :retry_bytes) AS retried;
SELECT sift._test_shm_manifest_stat('evictions') - :retry_evictions = 72 AS counted_each_snapshot,
       sift._test_shm_manifest_stat('snaps_live') = 0 AS evicted_all_snapshots;
SELECT sift._test_shm_release(0, :retry_bytes);
SELECT count(sift._test_shm_manifest_invalidate(rel::oid, false)) AS invalidated
FROM generate_series(960100, 960171) AS rel;
SELECT sift._test_shm_release(0, :squeezed);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
