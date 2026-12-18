-- Format 2.4 Lane F24-C: 64 KiB Blocked Sections (bit 38) + Wide v3 + Row-Pack v2
-- Verifies:
--   1. Blocked SEC_PREAGG (64 KiB blocks, per-block CRC32C, fresh compat bit 38, bit 36 clear)
--      across both ordinary (sift_part_write) and streaming (stream_finish) builds.
--   2. Selective slice reads decode strictly bounded bytes (< total raw_len) with exact
--      EXCEPT ALL parity against heap and sift.check() = 0.
--   3. Fault injection cleanly rejects:
--      - blocked_dir (SiftSecBlockDesc CRC mismatch)
--      - blocked_block (per-block CRC32C mismatch)
--      - wide_dir (Wide v3 24 B block directory CRC in stream header)
--      - wide_footer_hdr (Wide v3 footer header CRC)
--      - rowpack_meta (Row-Pack v2 header/col metadata CRC)
--      - rowpack_block (Row-Pack v2 per-block 4 B CRC32C)
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION meta_compat_flags(rel regclass) RETURNS int8
AS 'pg_sift', 'sift_test_meta_compat_flags' LANGUAGE C STRICT;

CREATE FUNCTION blocked_sec_stats(reset bool)
RETURNS TABLE(blocks_decoded int8, bytes_decoded int8, comp_bytes_read int8, dir_opens int8, cache_hits int8)
AS 'pg_sift', 'sift_test_blocked_sec_stats' LANGUAGE C STRICT;

CREATE FUNCTION blocked_sec_info(rel regclass)
RETURNS TABLE(part_gen int8, tag int4, flags int4, stored_len int8, raw_len int8, nblocks int4, block_size int4)
AS 'pg_sift', 'sift_test_blocked_sec_info' LANGUAGE C STRICT;

CREATE FUNCTION part_corrupt(rel regclass, target text) RETURNS int8
AS 'pg_sift', 'sift_test_part_corrupt' LANGUAGE C STRICT;

CREATE FUNCTION row_pack_policy(pct int4) RETURNS int4
AS 'pg_sift', 'sift_test_f2_row_pack_policy' LANGUAGE C STRICT;

-- =====================================================================
-- 1. Ordinary build: 64 KiB blocked SEC_PREAGG + bounded selective read
-- =====================================================================
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE f24_ord (
    id int NOT NULL,
    entity_id int NOT NULL,
    cat_id int NOT NULL,
    metric int NOT NULL
);
INSERT INTO f24_ord
SELECT i, (i - 1) / 40, (i * 13) % 64, (i * 17) % 1000
-- SEC_PREAGG must span at least 3 blocks: a selective read decodes the header block plus its data block, fewer than all
FROM generate_series(1, 24000) i;

CREATE INDEX f24_ord_idx ON f24_ord USING sift_col (entity_id, cat_id, metric)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');

-- Compat bit 38 (SIFT_F24_BLOCKED_SECTIONS) set, bit 36 clear
SELECT (meta_compat_flags('f24_ord_idx') & (1::bigint << 38)) <> 0 AS ord_has_f24_bit38,
       (meta_compat_flags('f24_ord_idx') & (1::bigint << 36)) = 0 AS ord_bit36_clear;

-- Blocked SEC_PREAGG has > 1 block of 65536 bytes
SELECT count(*) > 0 AS has_blocked_sec,
       bool_and((flags & 16) = 16) AS all_blocked_flag,
       bool_and(block_size = 65536) AS all_64k_blocks,
       sum(nblocks) >= 2 AS multi_block,
       sum(raw_len) > 65536 AS raw_gt_64k
FROM blocked_sec_info('f24_ord_idx')
WHERE tag = 513;

-- Selective query decodes strictly fewer bytes than full raw SEC_PREAGG
SELECT (blocked_sec_stats(true)).blocks_decoded >= 0 AS stats_reset;
SELECT cat_id, sum(metric), count(*)
FROM f24_ord
WHERE entity_id = 250
GROUP BY cat_id
ORDER BY cat_id
LIMIT 5;

SELECT st.blocks_decoded > 0 AS ord_decoded_some,
       st.bytes_decoded > 0 AND st.bytes_decoded < info.total_raw AS ord_decoded_bounded
FROM blocked_sec_stats(true) st,
     (SELECT sum(raw_len) AS total_raw FROM blocked_sec_info('f24_ord_idx') WHERE tag = 513) info;

-- Exact EXCEPT ALL parity against heap + sift.check() = 0
SELECT sift_helpers.f2_same(
    'SELECT entity_id, cat_id, sum(metric), count(*) FROM f24_ord WHERE entity_id BETWEEN 240 AND 260 GROUP BY entity_id, cat_id'
) AS ord_parity_ok;
SELECT count(*) AS ord_check_errors FROM sift.check('f24_ord_idx', true);

-- =====================================================================
-- 2. Streaming build (> 512 KiB SEC_GRANULES): blocked SEC_PREAGG
-- =====================================================================
CREATE TABLE f24_stream (
    id int NOT NULL,
    entity_id int NOT NULL,
    cat_id int NOT NULL,
    metric int NOT NULL,
    payload text NOT NULL
);
INSERT INTO f24_stream
SELECT i, (i - 1) / 40, (i * 13) % 64, (i * 17) % 1000, repeat(md5(i::text), 2)
-- SEC_PREAGG must span at least 3 blocks: a selective read decodes the header block plus its data block, fewer than all
FROM generate_series(1, 24000) i;

CREATE INDEX f24_stream_idx ON f24_stream USING sift_col (entity_id, cat_id, metric, payload)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');

SELECT (meta_compat_flags('f24_stream_idx') & (1::bigint << 38)) <> 0 AS stream_has_f24_bit38,
       (meta_compat_flags('f24_stream_idx') & (1::bigint << 36)) = 0 AS stream_bit36_clear;

SELECT count(*) > 0 AS stream_has_blocked_sec,
       bool_and((flags & 16) = 16) AS stream_all_blocked,
       bool_and(block_size = 65536) AS stream_64k_blocks,
       sum(nblocks) >= 2 AS stream_multi_block
FROM blocked_sec_info('f24_stream_idx')
WHERE tag = 513;

SELECT (blocked_sec_stats(true)).blocks_decoded >= 0 AS stream_stats_reset;
SELECT cat_id, sum(metric), count(*)
FROM f24_stream
WHERE entity_id = 250
GROUP BY cat_id
ORDER BY cat_id
LIMIT 5;

SELECT st.blocks_decoded > 0 AS stream_decoded_some,
       st.bytes_decoded > 0 AND st.bytes_decoded < info.total_raw AS stream_decoded_bounded
FROM blocked_sec_stats(true) st,
     (SELECT sum(raw_len) AS total_raw FROM blocked_sec_info('f24_stream_idx') WHERE tag = 513) info;

SELECT sift_helpers.f2_same(
    'SELECT entity_id, cat_id, sum(metric), count(*) FROM f24_stream WHERE entity_id BETWEEN 240 AND 260 GROUP BY entity_id, cat_id'
) AS stream_parity_ok;
SELECT count(*) AS stream_check_errors FROM sift.check('f24_stream_idx', true);

-- =====================================================================
-- 3. Blocked section fault injection: blocked_dir & blocked_block
-- =====================================================================
CREATE INDEX f24_ord_fi_dir ON f24_ord USING sift_col (entity_id, cat_id, metric)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
SELECT part_corrupt('f24_ord_fi_dir', 'blocked_dir') IS NOT NULL AS corrupted_blocked_dir;
SELECT count(*) > 0 AS blocked_dir_rejected FROM sift.check('f24_ord_fi_dir', true);

CREATE INDEX f24_ord_fi_blk ON f24_ord USING sift_col (entity_id, cat_id, metric)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
SELECT part_corrupt('f24_ord_fi_blk', 'blocked_block') IS NOT NULL AS corrupted_blocked_block;
SELECT count(*) > 0 AS blocked_blk_rejected FROM sift.check('f24_ord_fi_blk', true);

RESET sift.test_limits;

-- =====================================================================
-- 4. Wide v3: directory CRC + footer header CRC fault injection
-- =====================================================================
SET sift.test_limits = 'wide_part_min_cols=1';
CREATE TABLE f24_wide (id int NOT NULL, entity_id int NOT NULL, dim_id int NOT NULL, metric int NOT NULL, payload text NOT NULL);
INSERT INTO f24_wide
SELECT i, 1 + (i % 50), i % 10, (i * 17) % 1000, md5(i::text)
FROM generate_series(1, 3000) i;

CREATE INDEX f24_wide_idx1 ON f24_wide USING sift_col (id, entity_id, dim_id, metric, payload) WITH (key_order = 'entity_id');
CREATE INDEX f24_wide_idx2 ON f24_wide USING sift_col (id, entity_id, dim_id, metric, payload) WITH (key_order = 'entity_id');

SELECT sift_helpers.f2_same('SELECT dim_id, count(*), sum(metric) FROM f24_wide GROUP BY dim_id') AS wide_v3_parity_ok;
SELECT count(*) AS wide_v3_check_errors FROM sift.check('f24_wide_idx1', true);

SELECT part_corrupt('f24_wide_idx1', 'wide_dir') IS NOT NULL AS corrupted_wide_dir;
SELECT count(*) > 0 AS wide_dir_rejected FROM sift.check('f24_wide_idx1', true);

SELECT part_corrupt('f24_wide_idx2', 'wide_footer_hdr') IS NOT NULL AS corrupted_wide_footer_hdr;
SELECT count(*) > 0 AS wide_footer_hdr_rejected FROM sift.check('f24_wide_idx2', true);
RESET sift.test_limits;

-- =====================================================================
-- 5. Row-Pack v2: metadata CRC + per-block 4 B CRC32C fault injection
-- =====================================================================
SELECT row_pack_policy(100000) >= 0 AS rpack_policy_set;

CREATE TABLE f24_rpack1 (id int PRIMARY KEY, k int NOT NULL, v int NOT NULL, label text NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO f24_rpack1 SELECT i, i % 100, i * 3, 'row_' || i FROM generate_series(1, 5000) i;
SELECT sift.table_maintain('f24_rpack1') IS NOT NULL AS rpack1_maintained;
ANALYZE f24_rpack1;
SELECT id, k, v, label FROM f24_rpack1 WHERE id = 1;
SELECT count(*) AS rpack1_check_errors FROM sift.check('f24_rpack1');

CREATE TABLE f24_rpack2 (id int PRIMARY KEY, k int NOT NULL, v int NOT NULL, label text NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO f24_rpack2 SELECT i, i % 100, i * 3, 'row_' || i FROM generate_series(1, 5000) i;
SELECT sift.table_maintain('f24_rpack2') IS NOT NULL AS rpack2_maintained;
ANALYZE f24_rpack2;

-- Flip Row-Pack v2 header/col metadata -> point lookup rejects via metadata CRC (id = 100 misses gcache block 0)
SELECT part_corrupt('f24_rpack1', 'rowpack_meta') IS NOT NULL AS corrupted_rpack_meta;
DO $$
DECLARE
    got_err boolean := false;
BEGIN
    SET LOCAL enable_seqscan = off;
    BEGIN
        PERFORM id, k, v, label FROM f24_rpack1 WHERE id = 100;
    EXCEPTION WHEN OTHERS THEN
        got_err := true;
    END;
    IF NOT got_err THEN
        RAISE EXCEPTION 'expected rowpack_meta CRC error on point lookup';
    END IF;
END $$;
SELECT count(*) > 0 AS rpack_meta_rejected FROM sift.check('f24_rpack1');

-- Flip Row-Pack v2 block 0 payload -> point lookup rejects via per-block CRC32C
SELECT part_corrupt('f24_rpack2', 'rowpack_block') IS NOT NULL AS corrupted_rpack_block;
DO $$
DECLARE
    got_err boolean := false;
BEGIN
    SET LOCAL enable_seqscan = off;
    BEGIN
        PERFORM id, k, v, label FROM f24_rpack2 WHERE id = 1;
    EXCEPTION WHEN OTHERS THEN
        got_err := true;
    END;
    IF NOT got_err THEN
        RAISE EXCEPTION 'expected rowpack_block CRC error on point lookup';
    END IF;
END $$;
SELECT count(*) > 0 AS rpack_block_rejected FROM sift.check('f24_rpack2');

SELECT row_pack_policy(40) >= 0 AS rpack_policy_reset;

DROP TABLE f24_ord, f24_stream, f24_wide, f24_rpack1, f24_rpack2;
DROP FUNCTION row_pack_policy(int4);
DROP FUNCTION part_corrupt(regclass, text);
DROP FUNCTION blocked_sec_info(regclass);
DROP FUNCTION blocked_sec_stats(bool);
DROP FUNCTION meta_compat_flags(regclass);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
