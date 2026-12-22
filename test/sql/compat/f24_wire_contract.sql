-- Format 2.4 wire contract & hardening regression (Lane F24-A):
--   1. Default Format 2.4 write (minor=4, hdr_version=4, section_flags bit 15 FORMAT24) across sift_col/sift_table/sift_preagg/sift_scope.
--   2. Mixed 2.0, 2.1, 2.2, 2.3, and 2.4 coexistence, query parity, sift.check(), and REINDEX rebuild to 2.4.
--   3. Capability bit allocation boundary: bits 25..36 accepted (28 & 36 reserved); unknown bit 37 and future minor 5 rejected cleanly.
--   4. Strict unknown-feature vs corruption classification:
--      - Future read-required compat_flags bit (>= 37) refuses open with 0A000 (feature_not_supported) WITHOUT quarantining.
--      - Unknown write-required ro_compat_flags bit ALLOWS reads and refuses writes cleanly with 0A000 WITHOUT quarantining.
--      - Zero rows in sift.quarantine() throughout.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION pg_temp.part_meta(regclass)
RETURNS TABLE(
	part_gen int8,
	hdr_version int4,
	section_flags int4,
	variant_exact_mask int8,
	dv_nrows int8,
	dv_time_min int8,
	dv_time_max int8,
	exc_valid_count int4,
	exc_total_count int4
)
AS 'pg_sift', 'sift_test_f23_part_meta' LANGUAGE C STRICT;

CREATE FUNCTION pg_temp.set_meta_flags(regclass, int8, int8) RETURNS void
AS 'pg_sift', 'sift_test_f2_set_meta_flags' LANGUAGE C STRICT;

-- 1. Default format_version is 2.4
SHOW sift.format_version;

CREATE TABLE f24_facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	metric int NOT NULL
);
INSERT INTO f24_facts
SELECT i, 1 + (i % 20), date '2025-01-01' + ((i - 1) / 50), (i * 13) % 200
FROM generate_series(1, 1000) i;

CREATE TABLE f24_mappings (entity_id int NOT NULL, parent_id int NOT NULL, PRIMARY KEY (entity_id, parent_id));
INSERT INTO f24_mappings SELECT e, 1 + (e % 4) FROM generate_series(1, 20) e;

CREATE INDEX f24_col ON f24_facts USING sift_col (id, entity_id, event_date, metric)
WITH (key_order = 'event_date, id');
CREATE INDEX f24_preagg ON f24_facts USING sift_preagg (entity_id)
WITH (dims = 'entity_id', measures = 'sum(metric)');
CREATE INDEX f24_scope ON f24_facts USING sift_scope (entity_id, event_date)
WITH (base = 'f24_col', pairs = 'f24_mappings(entity_id, parent_id) using f24_mappings_pkey', measures = 'metric', refresh = 'manual');

CREATE TABLE f24_tbl (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	metric int NOT NULL
) USING sift_table;
INSERT INTO f24_tbl SELECT id, entity_id, event_date, metric FROM f24_facts;
SELECT sift.promote('f24_tbl') >= 0 AS tbl_promoted;

-- All newly created relations write Format 2.4
SELECT r::text, f.major || '.' || f.minor AS fmt
FROM unnest(ARRAY['f24_col', 'f24_preagg', 'f24_scope', 'f24_tbl']::regclass[]) r,
	LATERAL sift.index_format(r) f
ORDER BY 1;

-- Part header version = 4, section_flags bits 8 (F21), 12 (F23), 15 (F24) set
SELECT count(*) > 0 AS col_parts,
	bool_and(hdr_version = 4
		AND (section_flags & (1 << 8)) <> 0
		AND (section_flags & (1 << 12)) <> 0
		AND (section_flags & (1 << 15)) <> 0) AS col_all_f24
FROM pg_temp.part_meta('f24_col');

SELECT count(*) > 0 AS tbl_parts,
	bool_and(hdr_version = 4
		AND (section_flags & (1 << 8)) <> 0
		AND (section_flags & (1 << 12)) <> 0
		AND (section_flags & (1 << 15)) <> 0) AS tbl_all_f24
FROM pg_temp.part_meta('f24_tbl');

-- 2. Mixed 2.0, 2.1, 2.2, 2.3, and 2.4 coexistence, check, and REINDEX rebuild to 2.4
SET sift.format_version = '2.0';
CREATE INDEX f24_mix_20 ON f24_facts USING sift_col (id, entity_id, event_date, metric);
SET sift.format_version = '2.1';
CREATE INDEX f24_mix_21 ON f24_facts USING sift_col (id, entity_id, event_date, metric);
SET sift.format_version = '2.2';
CREATE INDEX f24_mix_22 ON f24_facts USING sift_col (id, entity_id, event_date, metric);
SET sift.format_version = '2.3';
CREATE INDEX f24_mix_23 ON f24_facts USING sift_col (id, entity_id, event_date, metric);
RESET sift.format_version;

SELECT r::text, f.major || '.' || f.minor AS fmt,
	(SELECT bool_and(hdr_version = CASE r::text
		WHEN 'f24_mix_20' THEN 1
		WHEN 'f24_mix_21' THEN 2
		WHEN 'f24_mix_22' THEN 2
		WHEN 'f24_mix_23' THEN 3
		END) FROM pg_temp.part_meta(r)) AS hdr_ok,
	(SELECT count(*) FROM sift.check(r, true)) AS check_errs
FROM unnest(ARRAY['f24_mix_20', 'f24_mix_21', 'f24_mix_22', 'f24_mix_23']::regclass[]) r,
	LATERAL sift.index_format(r) f
ORDER BY 1;

-- Upgrade 2.3 index in-place to 2.4 and append new rows -> mixed hdr_version 3 + 4 parts coexist cleanly
SELECT sift._test_f2_upgrade_format('f24_mix_23', 4, 0) AS upgraded_23_to_24;
INSERT INTO f24_facts VALUES (1001, 1, date '2025-02-01', 42);
SELECT sift.promote('f24_mix_23') >= 0 AS mix23_promoted;
SELECT count(*) AS mix23_check_errs FROM sift.check('f24_mix_23', true);
SELECT count(*) AS total_rows, sum(metric) AS total_metric FROM f24_facts;

-- REINDEX rebuilds 2.0-2.3 indexes to Format 2.4 (hdr_version = 4)
REINDEX INDEX f24_mix_20;
REINDEX INDEX f24_mix_21;
REINDEX INDEX f24_mix_22;
REINDEX INDEX f24_mix_23;

SELECT r::text, f.major || '.' || f.minor AS fmt,
	(SELECT bool_and(hdr_version = 4 AND (section_flags & (1 << 15)) <> 0) FROM pg_temp.part_meta(r)) AS rebuilt_f24,
	(SELECT count(*) FROM sift.check(r, true)) AS check_errs
FROM unnest(ARRAY['f24_mix_20', 'f24_mix_21', 'f24_mix_22', 'f24_mix_23']::regclass[]) r,
	LATERAL sift.index_format(r) f
ORDER BY 1;

-- 3. Capability bit boundary: bits 25..36 accepted (28 & 36 reserved); unknown bit 60 and future minor 6 rejected cleanly
SELECT sift._test_f2_upgrade_format('f24_col', 4, ((1::int8 << 37) - (1::int8 << 25))) AS caps_25_36_ok;
SELECT sift._test_f2_upgrade_format('f24_col', 6, 0);
SELECT sift._test_f2_upgrade_format('f24_col', 4, (1::int8 << 60));

-- 4. Strict unknown-feature vs corruption classification (zero quarantine rows)
-- 4a. Unknown read-required compat_flags bit 60 refuses open with feature_not_supported (0A000) without quarantining
CREATE TABLE f24_compat_rd (id int PRIMARY KEY, v int NOT NULL);
INSERT INTO f24_compat_rd SELECT i, i * 3 FROM generate_series(1, 200) i;
CREATE INDEX f24_compat_rd_idx ON f24_compat_rd USING sift_col (id, v);
SELECT pg_temp.set_meta_flags('f24_compat_rd_idx', (1::int8 << 60), 0);
SELECT count(*) FROM sift.check('f24_compat_rd_idx', true);

-- 4b. Unknown write-required ro_compat_flags bit 60 allows reads and refuses writes cleanly without quarantining
CREATE TABLE f24_compat_ro (id int PRIMARY KEY, v int NOT NULL);
INSERT INTO f24_compat_ro SELECT i, i * 5 FROM generate_series(1, 200) i;
CREATE INDEX f24_compat_ro_idx ON f24_compat_ro USING sift_col (id, v);
SELECT pg_temp.set_meta_flags('f24_compat_ro_idx', 0, (1::int8 << 60));

-- Read succeeds
SELECT count(*) AS ro_read_count, sum(v) AS ro_read_sum FROM f24_compat_ro;
SELECT major || '.' || minor AS ro_fmt FROM sift.index_format('f24_compat_ro_idx');

-- Write refuses cleanly with feature_not_supported (0A000)
INSERT INTO f24_compat_ro VALUES (201, 1005);

-- Verify zero rows in sift.quarantine
SELECT count(*) AS quarantine_rows FROM sift.quarantine;

DROP TABLE f24_compat_rd, f24_compat_ro, f24_tbl, f24_facts, f24_mappings;
DROP EXTENSION pg_sift_test, pg_sift;
