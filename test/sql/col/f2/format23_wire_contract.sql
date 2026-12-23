-- Format 2.3 wire contract regression (v6.0.0rc8 Phase 0):
--   1. Default Format 2.3 write (minor=3, hdr_version=3, section_flags bit 12) across sift_col/sift_table/sift_preagg/sift_scope + derived status note.
--   2. Capability bits 25..36 accepted; unknown bit 37 and future minor 4 rejected.
--   3. Explicit section tag registry (SEC_TID_OFFSETS + 0x0216..0x021B + 0x041C..0x0422 known; retired 0x020A/0x0301..0x0304 rejected).
--   4. Transitional Format 2.0/2.1/2.2 read, parity, sift.check(), and REINDEX rebuild to Format 2.3.
--   5. variant_exact_mask + SiftVariantExcSummary.class_flags populated and exact.
--   6. section_flags bits 5-6 (DV_TAIL_KNOWN / HAS_DELTA_TAIL) + dv_nrows/dv_time_min/dv_time_max lifecycle.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION pg_temp.section_known(int4) RETURNS bool
AS 'pg_sift', 'sift_test_f23_section_known' LANGUAGE C STRICT;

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

-- 1. Default format_version is 2.4 (Format 2.3 contract also tested at current minor)
SHOW sift.format_version;

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	metric int NOT NULL,
	doc jsonb
);
INSERT INTO facts
SELECT i, 1 + (i % 20), date '2025-01-01' + ((i - 1) / 50), (i * 11) % 200,
	CASE WHEN i % 100 = 0
		THEN jsonb_build_object('score', 'not-a-number', 'tag', 'special')
		ELSE jsonb_build_object('score', (i % 50), 'tag', 't' || (i % 5))
	END
FROM generate_series(1, 1000) i;

CREATE TABLE dim_mappings (entity_id int NOT NULL, parent_id int NOT NULL, PRIMARY KEY (entity_id, parent_id));
INSERT INTO dim_mappings SELECT e, 1 + (e % 4) FROM generate_series(1, 20) e;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, metric, doc)
WITH (key_order = 'event_date, id', paths = 'doc.score int8, doc.tag astext');
CREATE INDEX facts_preagg ON facts USING sift_preagg (entity_id)
WITH (dims = 'entity_id', measures = 'sum(metric)');
CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, event_date)
WITH (base = 'facts_col', pairs = 'dim_mappings(entity_id, parent_id) using dim_mappings_pkey', measures = 'metric', refresh = 'manual');

CREATE TABLE facts_tbl (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	metric int NOT NULL
) USING sift_table;
INSERT INTO facts_tbl SELECT id, entity_id, event_date, metric FROM facts;
SELECT sift.promote('facts_tbl') >= 0 AS tbl_promoted;

-- All newly created relations write Format 2.3 and derived status reports 2.3 (no hardcoded 2.1)
SELECT r::text, f.major || '.' || f.minor AS fmt
FROM unnest(ARRAY['facts_col', 'facts_preagg', 'facts_scope', 'facts_tbl']::regclass[]) r,
	LATERAL sift.index_format(r) f
ORDER BY 1;

SELECT relname, format_major, format_minor, format_note
FROM (
	SELECT 'facts_preagg' AS relname, * FROM sift.status('facts_preagg')
	UNION ALL
	SELECT 'facts_scope' AS relname, * FROM sift.status('facts_scope')
) s
ORDER BY 1;

-- Part header version = 4, section_flags bit 8 (FORMAT21) + bit 12 (FORMAT23) set
SELECT count(*) > 0 AS col_parts,
	bool_and(hdr_version = 4 AND (section_flags & (1 << 8)) <> 0 AND (section_flags & (1 << 12)) <> 0) AS col_all_f23
FROM pg_temp.part_meta('facts_col');

SELECT count(*) > 0 AS tbl_parts,
	bool_and(hdr_version = 4 AND (section_flags & (1 << 8)) <> 0 AND (section_flags & (1 << 12)) <> 0) AS tbl_all_f23
FROM pg_temp.part_meta('facts_tbl');

-- 2. Capability bits 25..41 accepted; an unallocated bit and future minor 6 rejected
SELECT sift._test_f2_upgrade_format('facts_col', 4, ((1::int8 << 42) - (1::int8 << 25))) AS caps_25_41_ok;
SELECT sift._test_f2_upgrade_format('facts_col', 6, 0);
DO $$
BEGIN
	PERFORM sift._test_f2_upgrade_format('facts_col', 4, sift._test_f2_unallocated_compat_bit());
EXCEPTION WHEN feature_not_supported THEN
	RAISE WARNING 'unallocated capability bit rejected: %', SQLERRM LIKE 'sift: unknown format capability bits %';
END $$;

-- 3. Explicit section tag registry
SELECT
	pg_temp.section_known(x'0105'::int4) AS tid_offsets_known,
	(SELECT bool_and(pg_temp.section_known(t)) FROM generate_series(x'0216'::int4, x'021B'::int4) t) AS f23_base_tags_known,
	(SELECT bool_and(pg_temp.section_known(t)) FROM generate_series(x'041C'::int4, x'0423'::int4) t) AS f23_scope_tags_known,
	NOT pg_temp.section_known(x'020A'::int4)
		AND NOT pg_temp.section_known(x'0301'::int4)
		AND NOT pg_temp.section_known(x'0302'::int4)
		AND NOT pg_temp.section_known(x'0303'::int4)
		AND NOT pg_temp.section_known(x'0304'::int4)
		AND NOT pg_temp.section_known(x'0000'::int4)
		AND NOT pg_temp.section_known(x'0427'::int4) AS retired_and_unknown_rejected;

-- 4. Transitional Format 2.0, 2.1, 2.2 read + check + REINDEX rebuild to Format 2.3
SET sift.format_version = '2.0';
CREATE INDEX facts_col_20 ON facts USING sift_col (id, entity_id, event_date, metric);
SET sift.format_version = '2.1';
CREATE INDEX facts_col_21 ON facts USING sift_col (id, entity_id, event_date, metric);
SET sift.format_version = '2.2';
CREATE INDEX facts_col_22 ON facts USING sift_col (id, entity_id, event_date, metric);
RESET sift.format_version;

SELECT r::text, f.major || '.' || f.minor AS fmt,
	(SELECT bool_and(hdr_version = CASE r::text WHEN 'facts_col_20' THEN 1 ELSE 2 END) FROM pg_temp.part_meta(r)) AS hdr_ok,
	(SELECT count(*) FROM sift.check(r, true)) AS check_errs
FROM unnest(ARRAY['facts_col_20', 'facts_col_21', 'facts_col_22']::regclass[]) r,
	LATERAL sift.index_format(r) f
ORDER BY 1;

REINDEX INDEX facts_col_20;
REINDEX INDEX facts_col_21;
REINDEX INDEX facts_col_22;

SELECT r::text, f.major || '.' || f.minor AS fmt,
	(SELECT bool_and(hdr_version = 4 AND (section_flags & (1 << 12)) <> 0) FROM pg_temp.part_meta(r)) AS rebuilt_f23,
	(SELECT count(*) FROM sift.check(r, true)) AS check_errs
FROM unnest(ARRAY['facts_col_20', 'facts_col_21', 'facts_col_22']::regclass[]) r,
	LATERAL sift.index_format(r) f
ORDER BY 1;

-- 5. variant_exact_mask + SiftVariantExcSummary.class_flags
-- facts_tbl has no exceptions -> EXACT_MASK set, variant_exact_mask = -1 (all 64 bits set)
SELECT bool_and((section_flags & (1 << 2)) <> 0 AND variant_exact_mask = -1 AND exc_total_count = 0) AS clean_exact_mask_ok
FROM pg_temp.part_meta('facts_tbl');

-- facts_col has mixed-type exceptions on doc.score -> EXACT_MASK set, VARIANT_EXC set, at least one bit cleared, class_flags valid on every entry
SELECT bool_and((section_flags & (1 << 2)) <> 0 AND (section_flags & (1 << 1)) <> 0
	AND variant_exact_mask <> -1 AND exc_total_count > 0 AND exc_valid_count = exc_total_count) AS exc_mask_and_class_flags_ok
FROM pg_temp.part_meta('facts_col');

-- Typed-exception query parity vs heap
SELECT count(*) AS score_gt_40 FROM facts WHERE (doc->>'score') ~ '^[0-9]+$' AND (doc->>'score')::int > 40;

-- 6. section_flags bits 5-6 (DV_TAIL_KNOWN / HAS_DELTA_TAIL) + dv_nrows/dv_time_min/dv_time_max
CREATE TABLE facts_dv (
	id int NOT NULL,
	event_date date NOT NULL,
	metric int NOT NULL
);
INSERT INTO facts_dv
SELECT i, date '2025-01-01' + ((i - 1) / 1000), i % 100
FROM generate_series(1, 20000) i;
CREATE INDEX facts_dv_col ON facts_dv USING sift_col (id, event_date, metric)
WITH (key_order = 'event_date, id', track_changes = 'ctid');

-- First delete batch: bitmap index scan folds pending deletes into a fresh unsettled DV (DV_TAIL_KNOWN=1, HAS_DELTA_TAIL=0, DV_META=1, tight time range)
DELETE FROM facts_dv WHERE event_date = date '2025-01-01' AND id <= 100;
BEGIN;
SET LOCAL enable_seqscan = off;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = on;
SELECT count(*) AS after_del1 FROM facts_dv WHERE id > 0;
COMMIT;
SELECT
	bool_and((section_flags & (1 << 5)) <> 0) AS dv_tail_known,
	bool_and((section_flags & (1 << 6)) = 0) AS no_delta_tail_yet,
	bool_and((section_flags & (1 << 4)) <> 0) AS dv_meta_set,
	sum(dv_nrows) AS dv_nrows_sum,
	bool_and(dv_time_min <= dv_time_max AND dv_time_max < (date '2025-01-20' - date '2000-01-01')) AS dv_time_tight
FROM pg_temp.part_meta('facts_dv_col')
WHERE dv_nrows > 0;

-- Second small delete batch: bitmap scan folds into existing unsettled DV via in-place delta tail append (DV_TAIL_KNOWN=1, HAS_DELTA_TAIL=1, DV_META invalidated=0)
DELETE FROM facts_dv WHERE id BETWEEN 101 AND 200;
BEGIN;
SET LOCAL enable_seqscan = off;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = on;
SELECT count(*) AS after_del2 FROM facts_dv WHERE id > 0;
COMMIT;
SELECT
	bool_and((section_flags & (1 << 5)) <> 0) AS dv_tail_known_after_append,
	bool_and((section_flags & (1 << 6)) <> 0) AS has_delta_tail_after_append,
	bool_and((section_flags & (1 << 4)) = 0) AS dv_meta_invalidated_on_append
FROM pg_temp.part_meta('facts_dv_col')
WHERE dv_nrows > 0;

SELECT count(*) AS live_rows FROM facts_dv;
SELECT count(*) AS check_errs FROM sift.check('facts_dv_col', true);

SELECT count(*) = 2 AND bool_and(backend_visits > 0) AS visited
FROM sift._test_phases()
WHERE phase_id = 'col.wire.build' AND unit = 'count'
  AND resource_id IN ('exact_mask.visits', 'dv_set_meta.visits');

DROP TABLE facts_dv, facts_tbl, facts, dim_mappings;
DROP EXTENSION pg_sift_test, pg_sift;
