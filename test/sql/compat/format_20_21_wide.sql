-- Format 2.0 PAX + Format 2.1 WAL-logged Wide mixed-part query, compaction upgrade, and TRUNCATE/DROP safety:
-- 1. Builds Format 2.0 PAX parts in sift_col and sift_table (SIFT_F21_WIDE_PARTS bit stays 0).
-- 2. Upgrades both relations in place to Format 2.1 and flushes new Format 2.1 Wide parts
--    (fmt21_flags & 1 = 1) alongside existing Format 2.0 PAX parts in the SAME relation,
--    advertising SIFT_F21_WIDE_PARTS in the metapage.
-- 3. Verifies mixed 2.0 PAX + 2.1 Wide scans & aggregates match heap exactly.
-- 4. Compacts 2.0 PAX + 2.1 Wide -> 2.1 Wide, verifies TRUNCATE + re-insert cleanly reclaims
--    all wide extents with zero leaks, and sift.check() reports 0 errors.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'wide_part_min_cols=1';
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION wide_part_bytes(rel regclass) RETURNS int8
AS 'pg_sift', 'sift_test_wide_part_bytes' LANGUAGE C STRICT;

CREATE FUNCTION meta_compat_flags(rel regclass) RETURNS int8
AS 'pg_sift', 'sift_test_meta_compat_flags' LANGUAGE C STRICT;

-- Step 1: Create Format 2.0 relations with PAX parts
SET sift.format_version = '2.0';
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, dim_id int NOT NULL, metric int NOT NULL, payload text NOT NULL);
INSERT INTO facts SELECT i, 1 + (i % 50), i % 10, (i * 17) % 1000, md5(i::text) FROM generate_series(1, 3000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dim_id, metric, payload) WITH (key_order = 'entity_id');

CREATE TABLE items (id int PRIMARY KEY, entity_id int NOT NULL, dim_id int NOT NULL, metric int NOT NULL, payload text NOT NULL) USING sift_table;
INSERT INTO items SELECT i, 1 + (i % 50), i % 10, (i * 13) % 800, md5(i::text) FROM generate_series(1, 3000) i;
SELECT sift.promote('items') >= 0 AS items_20_promoted;
INSERT INTO items SELECT i, 1 + (i % 50), i % 10, (i * 13) % 800, md5(i::text) FROM generate_series(3001, 4500) i;
SELECT sift.promote('items') >= 0 AS items_20_promoted_2;
SELECT sift.merge('items', true) >= 0 AS items_20_merged;

SELECT bool_and(hdr_version = 1 AND fmt21_flags = 0) AS col_all_20_pax FROM sift._test_f2_part_versions('facts_col');
SELECT bool_and(hdr_version = 1 AND fmt21_flags = 0) AS tbl_all_20_pax FROM sift._test_f2_part_versions('items');
SELECT wide_part_bytes('facts_col') = 0 AS col_no_wide_under_20,
       wide_part_bytes('items') = 0 AS tbl_no_wide_under_20,
       (meta_compat_flags('facts_col') & 256) = 0 AS col_no_wide_compat_20,
       (meta_compat_flags('items') & 256) = 0 AS tbl_no_wide_compat_20;

-- Step 2: Upgrade to 2.1 and append new Format 2.1 Wide parts in the SAME relations
SET sift.format_version = '2.1';
SELECT sift._test_f2_upgrade_format('facts_col', 1, 0) AS col_fmt,
       sift._test_f2_upgrade_format('items', 1, 0) AS tbl_fmt;

INSERT INTO facts SELECT i, 1 + (i % 50), i % 10, (i * 17) % 1000, md5(i::text) FROM generate_series(3001, 6000) i;
SELECT sift.promote('facts_col') >= 0 AS col_21_promoted;

INSERT INTO items SELECT i, 1 + (i % 50), i % 10, (i * 13) % 800, md5(i::text) FROM generate_series(4501, 6000) i;
SELECT sift.promote('items') >= 0 AS tbl_21_promoted;

SELECT
	count(*) FILTER (WHERE hdr_version = 1 AND (fmt21_flags & 1) = 0) > 0 AS col_has_20_pax,
	count(*) FILTER (WHERE hdr_version = 2 AND (fmt21_flags & 1) = 1) > 0 AS col_has_21_wide
FROM sift._test_f2_part_versions('facts_col');

SELECT
	count(*) FILTER (WHERE hdr_version = 1 AND (fmt21_flags & 1) = 0) > 0 AS tbl_has_20_pax,
	count(*) FILTER (WHERE hdr_version = 2 AND (fmt21_flags & 1) = 1) > 0 AS tbl_has_21_wide
FROM sift._test_f2_part_versions('items');

SELECT wide_part_bytes('facts_col') > 0 AS col_has_wide_extents,
       wide_part_bytes('items') > 0 AS tbl_has_wide_extents,
       (meta_compat_flags('facts_col') & 256) = 256 AS col_has_wide_compat_21,
       (meta_compat_flags('items') & 256) = 256 AS tbl_has_wide_compat_21;

-- Step 3: Mixed 2.0 PAX + 2.1 Wide queries answer identically to heap
SELECT sift_helpers.f2_same('SELECT dim_id, count(*), sum(metric) FROM facts GROUP BY dim_id') AS mixed_col_agg_same;
SELECT sift_helpers.f2_same('SELECT id, metric, payload FROM facts WHERE entity_id IN (5, 19, 42) AND metric > 400') AS mixed_col_scan_same;
SELECT count(*), sum(metric) FROM items;
SELECT count(*) AS mixed_col_check_errors FROM sift.check('facts_col', true);
SELECT count(*) AS mixed_tbl_check_errors FROM sift.check('items');

-- Step 4: Compaction upgrades 2.0 PAX + 2.1 Wide cleanly into 2.1 Wide parts
SELECT sift.merge('facts_col', true) >= 0 AS col_merged,
       sift.merge('items', true) >= 0 AS tbl_merged;
VACUUM facts;
VACUUM items;

SELECT count(*) > 0 AS col_compacted, bool_and(hdr_version = 2 AND (fmt21_flags & 1) = 1) AS col_all_21_wide
FROM sift._test_f2_part_versions('facts_col');
SELECT count(*) > 0 AS tbl_compacted,
       count(*) FILTER (WHERE hdr_version = 2 AND (fmt21_flags & 1) = 1) > 0 AS tbl_has_21_wide
FROM sift._test_f2_part_versions('items');

SELECT sift_helpers.f2_same('SELECT dim_id, count(*), sum(metric) FROM facts GROUP BY dim_id') AS post_compact_agg_same;
SELECT count(*), sum(metric) FROM items;
SELECT count(*) AS post_col_check_errors FROM sift.check('facts_col', true);
SELECT count(*) AS post_tbl_check_errors FROM sift.check('items');

-- Step 5: TRUNCATE cleanly drops all WAL-logged wide extents and allows fresh Format 2.1 inserts
TRUNCATE items;
SELECT count(*), wide_part_bytes('items') FROM items;
INSERT INTO items SELECT i, 1 + (i % 10), i % 5, i * 2, md5(i::text) FROM generate_series(1, 500) i;
SELECT sift.promote('items') >= 0 AS post_trunc_promoted;
SELECT count(*), sum(metric), wide_part_bytes('items') > 0 AS has_fresh_wide FROM items;
SELECT count(*) AS post_trunc_check_errors FROM sift.check('items');

DROP TABLE facts, items;
DROP FUNCTION meta_compat_flags(regclass);
DROP FUNCTION wide_part_bytes(regclass);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
