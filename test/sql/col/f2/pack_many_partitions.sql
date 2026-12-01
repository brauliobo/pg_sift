-- Packing underfilled packed tails across P=128 partitions stays O(P) without O(P^2) manifest scans.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE TABLE items (id bigint, label text, value_num bigint, set_id bigint);
CREATE INDEX items_idx ON items USING sift_col (id, label, value_num, set_id) WITH (key_order = 'id');
SELECT sift._test_f2_split_many('items_idx', 1, NULL, 127, 1000) = 127 AS split_128;

\o /dev/null
SELECT sift._test_f2_add_part('items_idx', part_id, key_lo, 40, coalesce(key_lo, 0) + 10, part_id * 1000, 0, 1)
FROM sift._test_f2_partitions('items_idx');
SELECT sift._test_f2_add_part('items_idx', part_id, key_lo, 40, coalesce(key_lo, 0) + 100, part_id * 1000 + 200, 0, 1)
FROM sift._test_f2_partitions('items_idx');
SELECT sift._test_f2_add_part('items_idx', part_id, key_lo, 40, coalesce(key_lo, 0) + 200, part_id * 1000 + 400, 0, 1)
FROM sift._test_f2_partitions('items_idx');
\o

SELECT sift._test_f2_pack_tails('items_idx') = 384 AS initially_packed;

\o /dev/null
SELECT format('SELECT done FROM sift._test_f2_compact(''items_idx'', %s, %s, ARRAY[%s, %s]::int8[])', p.part_id, coalesce(p.key_lo::text, 'NULL'), g1, g2)
FROM sift._test_f2_partitions('items_idx') p,
LATERAL (SELECT (array_agg(part_gen ORDER BY part_gen))[1] AS g1, (array_agg(part_gen ORDER BY part_gen))[2] AS g2
		 FROM sift._test_f2_parts('items_idx', p.part_id, p.key_lo)) x \gexec
\o

SELECT pg_stat_force_next_flush();
SELECT coalesce(idx_blks_hit + idx_blks_read, 0) AS idx_before
FROM pg_statio_user_indexes WHERE indexrelname = 'items_idx' \gset

SELECT sift._test_f2_pack_tails('items_idx') > 0 AS repacked;

SELECT pg_stat_force_next_flush();
SELECT (idx_blks_hit + idx_blks_read) - :idx_before < 40 * 128 AS index_hits_linear
FROM pg_statio_user_indexes WHERE indexrelname = 'items_idx';

SELECT sift.col_maintain('items_idx') IS NOT NULL AS maintained;
SELECT 'verified' AS status FROM (SELECT sift.col_verify('items_idx')) v;

DROP TABLE items;
DROP EXTENSION pg_sift_test, pg_sift;
