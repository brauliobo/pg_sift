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

-- Interleave 4-block reusable holes with flushed parts so the holes cannot coalesce past 4 blocks
-- while metadata headroom stays below pages + reserve.
SELECT start AS a1, nblocks_out AS n1 FROM sift._test_f2_alloc('events_col', 4) \gset
\o /dev/null
INSERT INTO events SELECT g, md5(g::text) || md5((g * 7)::text) FROM generate_series(513, 768) g;
SELECT sift._test_f2_slab_flush('events_col', part_id, key_lo) FROM sift._test_f2_partitions('events_col');
\o
SELECT start AS a2, nblocks_out AS n2 FROM sift._test_f2_alloc('events_col', 4) \gset
\o /dev/null
INSERT INTO events SELECT g, md5(g::text) || md5((g * 7)::text) FROM generate_series(769, 1024) g;
SELECT sift._test_f2_slab_flush('events_col', part_id, key_lo) FROM sift._test_f2_partitions('events_col');
\o
SELECT start AS a3, nblocks_out AS n3 FROM sift._test_f2_alloc('events_col', 4) \gset
\o /dev/null
INSERT INTO events SELECT g, md5(g::text) || md5((g * 7)::text) FROM generate_series(1025, 1280) g;
SELECT sift._test_f2_slab_flush('events_col', part_id, key_lo) FROM sift._test_f2_partitions('events_col');
\o
SELECT start AS a4, nblocks_out AS n4 FROM sift._test_f2_alloc('events_col', 4) \gset
\o /dev/null
INSERT INTO events SELECT g, md5(g::text) || md5((g * 7)::text) FROM generate_series(1281, 2560) g;
SELECT sift._test_f2_slab_flush('events_col', part_id, key_lo) FROM sift._test_f2_partitions('events_col');
SELECT sift._test_f2_release('events_col', :a1, :n1, 'old');
SELECT sift._test_f2_release('events_col', :a2, :n2, 'old');
SELECT sift._test_f2_release('events_col', :a3, :n3, 'old');
SELECT sift._test_f2_release('events_col', :a4, :n4, 'old');
SELECT sift._test_f2_reclaim('events_col');
\o

SELECT relation_blocks = high_water AS aligned_before,
	reusable_blocks >= 16 AS has_holes,
	largest_free_extent <= 4 AS fragmented
FROM sift.space('events_col');
SELECT high_water AS hw_before FROM sift.space('events_col') \gset

\o /dev/null
SELECT sift._test_f2_tail_relocate('events_col');
\o

-- Online piece relocation must use existing lower metadata pages and shrink into the fragmented holes.
SELECT high_water < :hw_before AS shrank,
	relation_blocks = high_water AS aligned_after
FROM sift.space('events_col');

CREATE TABLE expected AS SELECT g AS id, md5(g::text) || md5((g * 7)::text) AS payload FROM generate_series(1, 2560) g;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET sift.enable_agg = off;
WITH actual AS MATERIALIZED (SELECT id, payload FROM events WHERE id >= 1)
SELECT count(*) AS differences
FROM ((TABLE actual EXCEPT ALL TABLE expected) UNION ALL (TABLE expected EXCEPT ALL TABLE actual)) d;
SELECT count(*) AS issues FROM sift.check('events_col', true);

DROP TABLE events, expected;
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
