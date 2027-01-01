-- Format 2.0 <-> 2.1 cross-version compatibility:
-- 1. Relations built under sift.format_version = '2.0' (sift_col, sift_table, scope summary, BM25) stay 2.0 on reads/writes/VACUUM after switching to '2.1'.
-- 2. In-place upgrade to 2.1 preserves existing 2.0 parts (hdr_version = 1) while new flushes write 2.1 parts (hdr_version = 2) in the SAME relation.
-- 3. Mixed 2.0 + 2.1 parts answer identically to heap, verify cleanly, and compact cleanly into 2.1 parts.
-- 4. New relations under default sift.format_version = '2.1' initialize directly at 2.1 with 2.1 parts.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse

SHOW sift.format_version;

CREATE FUNCTION f21_same(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE via_index text; via_heap text;
BEGIN
	SET LOCAL enable_seqscan = off; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = on;
	EXECUTE format('SELECT coalesce(string_agg(r::text, '','' ORDER BY r::text), '''') FROM (%s) r', q) INTO via_index;
	SET LOCAL enable_seqscan = on; SET LOCAL enable_bitmapscan = off; SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off;
	EXECUTE format('SELECT coalesce(string_agg(r::text, '','' ORDER BY r::text), '''') FROM (%s) r', q) INTO via_heap;
	RETURN CASE WHEN via_index = via_heap THEN 'same' ELSE 'DIFFERENT' END;
END $$;

-- 1. Build Format 2.0 relations (sift_col, sift_table, scope summary, BM25)
SET sift.format_version = '2.0';
CREATE TABLE f20_facts (id int PRIMARY KEY, entity_id int NOT NULL, dim_id int NOT NULL, event_date date NOT NULL, metric int NOT NULL, label text NOT NULL);
INSERT INTO f20_facts
SELECT i, 1 + (i % 40), i % 8, date '2025-01-01' + (i % 60), (i * 13) % 500, 'lbl-' || (i % 25)
FROM generate_series(1, 3000) i;
CREATE INDEX f20_facts_col ON f20_facts USING sift_col (id, entity_id, dim_id, event_date, metric, label) WITH (key_order = 'entity_id, event_date');

CREATE TABLE f20_groups (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id));
INSERT INTO f20_groups SELECT e, 1 + (e % 5) FROM generate_series(1, 40) e;
CREATE INDEX f20_facts_scope ON f20_facts USING sift_col (id, entity_id, dim_id, event_date, metric) WITH (scope = 'grp: entity_id -> f20_groups(entity_id, group_id)');

CREATE TABLE f20_tbl (id int PRIMARY KEY, entity_id int NOT NULL, dim_id int NOT NULL, metric int NOT NULL, label text NOT NULL) USING sift_table;
INSERT INTO f20_tbl SELECT i, 1 + (i % 40), i % 8, (i * 7) % 300, 'row-' || (i % 20) FROM generate_series(1, 2000) i;
SELECT sift.promote('f20_tbl') >= 0 AS f20_tbl_promoted;

CREATE TABLE f20_docs (id int PRIMARY KEY, body text NOT NULL);
INSERT INTO f20_docs SELECT i, 'analytics engine columnar token' || (i % 30) FROM generate_series(1, 200) i;
CREATE INDEX f20_docs_bm25 ON f20_docs USING sift (body);

SELECT r::text, f.major || '.' || f.minor AS fmt
FROM unnest(ARRAY['f20_facts_col', 'f20_facts_scope', 'f20_tbl']::regclass[]) r, LATERAL sift.index_format(r) f
ORDER BY 1;
SELECT count(*) > 0 AS has_20_parts, bool_and(hdr_version = 1 AND NOT desc_f21) AS all_parts_20
FROM sift._test_f2_part_versions('f20_facts_col');
SELECT count(*) > 0 AS has_20_tbl_parts, bool_and(hdr_version = 1 AND NOT desc_f21) AS all_tbl_parts_20
FROM sift._test_f2_part_versions('f20_tbl');

-- 2. Switch GUC to '2.1': existing 2.0 relations auto-preserve 2.0 on DML, flush, and VACUUM
SET sift.format_version = '2.1';
INSERT INTO f20_facts
SELECT i, 1 + (i % 40), i % 8, date '2025-03-01' + (i % 30), (i * 13) % 500, 'lbl-' || (i % 25)
FROM generate_series(3001, 3400) i;
UPDATE f20_facts SET metric = metric + 5 WHERE id % 15 = 0;
DELETE FROM f20_facts WHERE id % 29 = 0;
VACUUM f20_facts;

INSERT INTO f20_tbl SELECT i, 1 + (i % 40), i % 8, (i * 7) % 300, 'row-' || (i % 20) FROM generate_series(2001, 2300) i;
UPDATE f20_tbl SET metric = metric + 3 WHERE id % 11 = 0;
DELETE FROM f20_tbl WHERE id % 23 = 0;
VACUUM f20_tbl;

SELECT r::text, f.major || '.' || f.minor AS fmt
FROM unnest(ARRAY['f20_facts_col', 'f20_facts_scope', 'f20_tbl']::regclass[]) r, LATERAL sift.index_format(r) f
ORDER BY 1;
SELECT bool_and(hdr_version = 1 AND NOT desc_f21) AS col_still_20_parts FROM sift._test_f2_part_versions('f20_facts_col');
SELECT bool_and(hdr_version = 1 AND NOT desc_f21) AS tbl_still_20_parts FROM sift._test_f2_part_versions('f20_tbl');
SELECT f21_same('SELECT dim_id, count(*), sum(metric) FROM f20_facts GROUP BY dim_id') AS f20_col_agg_same;
SELECT f21_same('SELECT id, metric FROM f20_facts WHERE entity_id = 7 AND metric > 100') AS f20_col_scan_same;
SELECT count(*) AS bm25_hits FROM f20_docs WHERE body @@> 'analytics columnar';

-- 3. In-place upgrade 2.0 -> 2.1 + mixed 2.0 & 2.1 parts in the SAME relation
SELECT sift._test_f2_upgrade_format('f20_facts_col', 1, 0) AS col_upgraded,
       sift._test_f2_upgrade_format('f20_tbl', 1, 0) AS tbl_upgraded;
-- Monotonic: upgrading to 0 does not downgrade
SELECT sift._test_f2_upgrade_format('f20_facts_col', 0, 0) AS col_no_downgrade;
-- Reject unknown capability bit and future minor
SELECT sift._test_f2_upgrade_format('f20_facts_col', 6, 0);
SELECT sift._test_f2_upgrade_format('f20_facts_col', 1, (1::int8 << 62));

-- Append new batches under 2.1 so new flushed parts have hdr_version = 2 alongside existing hdr_version = 1 parts
INSERT INTO f20_facts
SELECT i, 1 + (i % 40), i % 8, date '2025-04-01' + (i % 30), (i * 13) % 500, 'lbl-' || (i % 25)
FROM generate_series(3401, 4200) i;
SELECT sift.promote('f20_facts_col') >= 0 AS col_promoted;

INSERT INTO f20_tbl
SELECT i, 1 + (i % 40), i % 8, (i * 7) % 300, 'row-' || (i % 20)
FROM generate_series(2301, 3100) i;
SELECT sift.promote('f20_tbl') >= 0 AS tbl_promoted;

SELECT count(*) FILTER (WHERE hdr_version = 1 AND NOT desc_f21) > 0 AS col_has_20,
       count(*) FILTER (WHERE hdr_version = 2 AND desc_f21) > 0 AS col_has_21
FROM sift._test_f2_part_versions('f20_facts_col');

SELECT count(*) FILTER (WHERE hdr_version = 1 AND NOT desc_f21) > 0 AS tbl_has_20,
       count(*) FILTER (WHERE hdr_version = 2 AND desc_f21) > 0 AS tbl_has_21
FROM sift._test_f2_part_versions('f20_tbl');

SELECT f21_same('SELECT dim_id, count(*), sum(metric) FROM f20_facts GROUP BY dim_id') AS mixed_col_agg_same;
SELECT f21_same('SELECT id, metric FROM f20_facts WHERE entity_id IN (3, 7, 19) AND metric > 200') AS mixed_col_scan_same;
SELECT count(*), sum(metric) FROM f20_tbl;
SELECT count(*) AS check_errors FROM sift.check('f20_facts_col', true);
SELECT count(*) AS tbl_check_errors FROM sift.check('f20_tbl');

-- Compaction merges mixed 2.0 + 2.1 parts cleanly into 2.1 parts
SELECT sift.merge('f20_facts_col', true) >= 0 AS col_merged;
SELECT sift.merge('f20_tbl', true) >= 0 AS tbl_merged;
SELECT count(*) > 0 AS col_compacted, bool_and(hdr_version = 2 AND desc_f21) AS col_all_21
FROM sift._test_f2_part_versions('f20_facts_col');
SELECT f21_same('SELECT dim_id, count(*), sum(metric) FROM f20_facts GROUP BY dim_id') AS post_compact_agg_same;
SELECT count(*) AS post_compact_check_errors FROM sift.check('f20_facts_col', true);

-- Upgrade the metapage to 2.2 with the existing 2.1 parts in place
SELECT sift._test_f2_upgrade_format('f20_facts_col', 2, 0) AS col_upgraded_22,
       sift._test_f2_upgrade_format('f20_tbl', 2, 0) AS tbl_upgraded_22;
SELECT f21_same('SELECT dim_id, count(*), sum(metric) FROM f20_facts GROUP BY dim_id') AS upgraded_22_agg_same;
SELECT count(*) AS upgraded_22_check_errors FROM sift.check('f20_tbl', true);

-- 4. New relations under default sift.format_version = '2.4' start at 2.4 directly
RESET sift.format_version;
CREATE TABLE f21_tbl (id int PRIMARY KEY, dim_id int NOT NULL, metric int NOT NULL) USING sift_table;
INSERT INTO f21_tbl SELECT i, i % 5, i * 2 FROM generate_series(1, 500) i;
SELECT sift.promote('f21_tbl') >= 0 AS f21_promoted;
SELECT major, minor FROM sift.index_format('f21_tbl');
SELECT count(*) > 0 AS f21_has_parts, bool_and(hdr_version = 4 AND desc_f21) AS f21_all_21
FROM sift._test_f2_part_versions('f21_tbl');

-- 5. A granule list lookup that keeps the lookup requests of its granules sets SIFT_F21_LOOKUP_REFS (bit 22): a library without it refuses the index as needing a
-- feature, not as damaged
CREATE FUNCTION pg_temp.require_compat(regclass, bigint) RETURNS void AS 'pg_sift', 'sift_test_f2_require_compat' LANGUAGE C STRICT;
CREATE TABLE lr_tenants (id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE lr_categories (id int PRIMARY KEY, kind text, raw_key text, category text);
CREATE INDEX lr_tenants_journal ON lr_tenants USING sift_col (id, kind) WITH (track_changes = 'id');
CREATE INDEX lr_categories_journal ON lr_categories USING sift_col (id, kind) WITH (track_changes = 'id');
CREATE INDEX lr_categories_key ON lr_categories (kind, raw_key);
INSERT INTO lr_tenants VALUES (1, 'a');
INSERT INTO lr_categories VALUES (1, 'a', 'x', 'first');
CREATE TABLE lr_facts (id int PRIMARY KEY, tenant_id int, occurred date, doc jsonb);
INSERT INTO lr_facts SELECT i, 1, DATE '2025-01-01', jsonb_build_object('items', jsonb_build_array(jsonb_build_object('key', 'x', 'score', i % 13)))
FROM generate_series(1, 256) i;
VACUUM (FREEZE, ANALYZE) lr_facts, lr_tenants, lr_categories;
CREATE INDEX lr_facts_col ON lr_facts USING sift_col (occurred, id, tenant_id, doc)
WITH (key_order = 'occurred, id', time_slice = '1 day', preagg = 'off', paths = 'doc.mapped astext, doc.items[]{key astext, score float8}');
CREATE INDEX lr_facts_items ON lr_facts USING sift_preagg (tenant_id)
WITH (unnest = 'doc.items', dims = 'category', measures = 'avg(score), per_fact', granularity = 'granule',
	  list_lookup = 'tenant_id -> lr_tenants(id, kind) | lr_categories(kind, raw_key=key) -> (category) where category IS NOT NULL bypass doc.mapped');
\pset format unaligned
SELECT c.relname, (m.compat_flags & (1::bigint << 22)) <> 0 AS lookup_refs
FROM pg_class c, LATERAL sift._test_f2_meta_caps(c.oid) m WHERE c.relname IN ('lr_facts_col', 'lr_facts_items') ORDER BY 1;
\pset format aligned
SELECT pg_temp.require_compat('lr_facts_items', compat_flags & ~(1::bigint << 22)) FROM sift._test_f2_meta_caps('lr_facts_items');
DROP TABLE lr_facts, lr_categories, lr_tenants;

-- 6. A relation created at 2.1 counts the rows at the extremes of its cube measures and sets SIFT_ROCOMPAT_PREAGG_EXTREMA (bit 9), which a library that would not
-- keep the counts cannot write; a relation created at 2.0 writes the cubes of Format 2.0 and never sets it, even upgraded in place
SELECT r::text, f.major || '.' || f.minor AS fmt, (m.ro_compat_flags & (1::bigint << 9)) <> 0 AS preagg_extrema
FROM unnest(ARRAY['f20_facts_col', 'f20_tbl', 'f21_tbl']::regclass[]) r, LATERAL sift.index_format(r) f, LATERAL sift._test_f2_meta_caps(r) m
ORDER BY 1;

DROP TABLE f21_tbl, f20_docs, f20_tbl, f20_facts, f20_groups CASCADE;
DROP FUNCTION f21_same(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
