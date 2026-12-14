\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=256';
SET maintenance_work_mem = '8MB';
SET work_mem = '4MB';
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE events (id int PRIMARY KEY, payload text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT g, md5(g::text) || md5((g * 7)::text) FROM generate_series(1, 512) g;
CREATE INDEX events_col ON events USING sift_col (id, payload)
WITH (key_order = 'id', track_changes = 'id');

-- Leave a small reusable hole below the tail with enough flushed parts that metadata headroom is tight.
SELECT * FROM sift._test_f2_alloc('events_col', 2) \gset
\o /dev/null
INSERT INTO events SELECT g, md5(g::text) || md5((g * 7)::text) FROM generate_series(513, 768) g;
SELECT sift._test_f2_slab_flush('events_col', part_id, key_lo) FROM sift._test_f2_partitions('events_col');
INSERT INTO events SELECT g, md5(g::text) || md5((g * 7)::text) FROM generate_series(769, 1024) g;
SELECT sift._test_f2_slab_flush('events_col', part_id, key_lo) FROM sift._test_f2_partitions('events_col');
INSERT INTO events SELECT g, md5(g::text) || md5((g * 7)::text) FROM generate_series(1025, 1280) g;
SELECT sift._test_f2_slab_flush('events_col', part_id, key_lo) FROM sift._test_f2_partitions('events_col');
INSERT INTO events SELECT g, md5(g::text) || md5((g * 7)::text) FROM generate_series(1281, 2048) g;
SELECT sift._test_f2_slab_flush('events_col', part_id, key_lo) FROM sift._test_f2_partitions('events_col');
SELECT sift._test_f2_release('events_col', :start, :nblocks_out, 'old');
SELECT sift._test_f2_reclaim('events_col');
\o

SELECT relation_blocks = high_water AS aligned_before,
	reusable_blocks >= 2 AS has_hole
FROM sift.space('events_col');
SELECT high_water AS hw_before FROM sift.space('events_col') \gset

\o /dev/null
SELECT sift._test_f2_tail_relocate('events_col');
\o

-- Tail relocation must not claim a new metadata slab at EOF when lower slabs cannot cover pages + reserve.
SELECT high_water <= :hw_before AS no_growth,
	relation_blocks = high_water AS aligned_after
FROM sift.space('events_col');

CREATE TABLE expected AS SELECT g AS id, md5(g::text) || md5((g * 7)::text) AS payload FROM generate_series(1, 2048) g;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET sift.enable_agg = off;
WITH actual AS MATERIALIZED (SELECT id, payload FROM events WHERE id >= 1)
SELECT count(*) AS differences
FROM ((TABLE actual EXCEPT ALL TABLE expected) UNION ALL (TABLE expected EXCEPT ALL TABLE actual)) d;
SELECT count(*) AS issues FROM sift.check('events_col', true);

DROP TABLE events, expected;

SET sift.test_limits = 'fsm_root_slabs=2,fsm_chain_slabs=2';
SET sift.backend_cache_kb = 0;
SET sift.enable_agg = on;
SET sift.agg_force = on;
CREATE TABLE churn (id int, a bigint) WITH (autovacuum_enabled = false);
INSERT INTO churn SELECT g, g FROM generate_series(1, 1000) g;
CREATE INDEX churn_col ON churn USING sift_col (id, a);
VACUUM churn;
\o /dev/null
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT count(sift._test_f2_release('churn_col', b, 1, 'now'))
FROM (SELECT sift._test_f2_meta_alloc('churn_col') b FROM generate_series(1, 1300)) x;
INSERT INTO churn SELECT g, g FROM generate_series(1001, 1100) g;
UPDATE churn SET a = a + 1 WHERE id % 10 = 0;
DELETE FROM churn WHERE id % 13 = 0;
COMMIT;
VACUUM churn;
VACUUM churn;
SELECT sift._test_f2_tail_relocate('churn_col');
VACUUM churn;
\o
SELECT relation_blocks < 1024 AS shrunk FROM sift.space('churn_col');
SELECT count(*), sum(a) FROM churn;
SELECT count(*) AS issues FROM sift.check('churn_col', true);
DROP TABLE churn;
RESET sift.backend_cache_kb;
RESET sift.agg_force;
RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_indexonlyscan;
RESET sift.enable_agg;
RESET sift.test_create_format1;
RESET sift.async_maintenance;
RESET sift.test_limits;
RESET maintenance_work_mem;
RESET work_mem;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET jit;
RESET client_min_messages;
DROP EXTENSION pg_sift_test, pg_sift;
