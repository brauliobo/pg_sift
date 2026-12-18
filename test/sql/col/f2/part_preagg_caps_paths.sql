-- Preagg section capability bits (bits 46 & 47) must match the actual
-- uncompressed PAG2 header version across inline, buffered, derived, and
-- truly-streamed (UNIQUE -> stage_merge -> stream_finish) writers.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION pg_temp.meta_caps(regclass, OUT major int, OUT minor int, OUT compat int8, OUT ro_compat int8)
RETURNS record AS 'pg_sift', 'sift_test_f2_meta_caps' LANGUAGE C STRICT;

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

CREATE FUNCTION pg_temp.blocked_sec_info(regclass)
RETURNS TABLE(
	part_gen int8,
	tag int4,
	flags int4,
	stored_len int8,
	raw_len int8,
	nblocks int4,
	blk_sz int4
)
AS 'pg_sift', 'sift_test_blocked_sec_info' LANGUAGE C STRICT;

CREATE FUNCTION pg_temp.derived_list_rows(regclass)
RETURNS TABLE(cat text, facts bigint, score double precision, bins int[], current boolean, has_enum boolean)
AS 'pg_sift', 'sift_test_derived_list' LANGUAGE C STRICT;

CREATE FUNCTION pg_temp.check_caps_contract(rel regclass)
RETURNS TABLE(
	idx text,
	fmt text,
	pag_version int4,
	has_soa_bytes bool,
	b46_soa bool,
	b47_cmp bool,
	b52_cnt bool,
	contract_ok bool,
	hdr_ver int4,
	sec_flags int4,
	chk_err int8
) LANGUAGE sql AS $$
	WITH c AS (SELECT * FROM pg_temp.meta_caps(rel)),
	     p AS (SELECT max(version) AS pag_version, coalesce(sum(soa_bytes), 0) > 0 AS has_soa_bytes
	           FROM sift._test_f2_preagg_soa_info(rel)),
	     m AS (SELECT max(hdr_version) AS hdr_ver, max(section_flags) AS sec_flags FROM pg_temp.part_meta(rel))
	SELECT rel::text,
	       c.major || '.' || c.minor,
	       p.pag_version,
	       p.has_soa_bytes,
	       (c.compat & (1::int8 << 46)) <> 0,
	       (c.compat & (1::int8 << 47)) <> 0,
	       (c.compat & (1::int8 << 52)) <> 0,
	       (((c.compat & (1::int8 << 46)) <> 0) = (p.pag_version >= 8))
	         AND (((c.compat & (1::int8 << 47)) <> 0) = (p.pag_version >= 5)),
	       m.hdr_ver,
	       m.sec_flags,
	       (SELECT count(*) FROM sift.check(rel, true))
	FROM c, p, m;
$$;

SET sift.test_limits = 'f2_granule_rows=64';

-- 1. Inline PAG2 v5 (tiny table fits header page, < 32 cells)
CREATE TABLE caps_tiny (id int NOT NULL, entity_id int NOT NULL, cat_id int NOT NULL, metric int NOT NULL);
INSERT INTO caps_tiny SELECT i, 1, i % 4, i * 10 FROM generate_series(1, 20) i;
CREATE INDEX ix_inline_v5 ON caps_tiny USING sift_col (entity_id, cat_id, metric)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');

-- 2. Buffered PAG2 v5 + Derived PAG2 v5 (< 32 cells/granule)
CREATE TABLE caps_v5 (id int NOT NULL, entity_id int NOT NULL, cat_id int NOT NULL, metric int NOT NULL);
INSERT INTO caps_v5 SELECT i, (i - 1) / 64, i % 4, (i * 17) % 1000 FROM generate_series(1, 640) i;
CREATE INDEX ix_buf_v5 ON caps_v5 USING sift_col (entity_id, cat_id, metric)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
CREATE INDEX ix_der_v5 ON caps_v5 USING sift_preagg (entity_id, cat_id)
WITH (measures = 'sum(metric)', granularity = 'granule');

-- 3. Buffered UNIQUE PAG2 v8 (< 512 KiB SEC_GRANULES, !streaming_started) + Derived PAG2 v8
CREATE TABLE caps_v8 (id int NOT NULL, entity_id int NOT NULL, cat_id int NOT NULL, metric int NOT NULL);
-- The derived part must spill past its header page: a one-page part has no payload pages to skip and writes no cell counts
INSERT INTO caps_v8 SELECT i, (i - 1) / 64, (i * 13) % 64, (i * 17) % 1000 FROM generate_series(1, 4800) i;
CREATE UNIQUE INDEX ix_uniq_buf_v8 ON caps_v8 USING sift_col (id) INCLUDE (entity_id, cat_id, metric)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
CREATE INDEX ix_der_v8 ON caps_v8 USING sift_preagg (entity_id, cat_id)
WITH (measures = 'sum(metric)', granularity = 'granule');

-- 4. Truly-streamed UNIQUE PAG2 v8 (> 512 KiB SEC_GRANULES -> stage_merge -> stream_finish)
CREATE TABLE caps_stream_v8 (id int NOT NULL, entity_id int NOT NULL, cat_id int NOT NULL, metric int NOT NULL, payload text NOT NULL);
INSERT INTO caps_stream_v8
SELECT i, (i - 1) / 64, (i * 13) % 64, (i * 17) % 1000, repeat(md5(i::text), 4)
FROM generate_series(1, 20000) i;
CREATE UNIQUE INDEX ix_uniq_stream_v8 ON caps_stream_v8 USING sift_col (id) INCLUDE (entity_id, cat_id, metric, payload)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');

-- 5. Truly-streamed UNIQUE PAG2 v5 (> 512 KiB SEC_GRANULES, < 32 cells/granule)
CREATE TABLE caps_stream_v5 (id int NOT NULL, entity_id int NOT NULL, cat_id int NOT NULL, metric int NOT NULL, payload text NOT NULL);
INSERT INTO caps_stream_v5
SELECT i, (i - 1) / 64, i % 4, (i * 17) % 1000, repeat(md5(i::text), 4)
FROM generate_series(1, 20000) i;
CREATE UNIQUE INDEX ix_uniq_stream_v5 ON caps_stream_v5 USING sift_col (id) INCLUDE (entity_id, cat_id, metric, payload)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');

-- 6. Older session format_version (2.3 and 2.1): buffered and streamed must agree on bits 46/47
SET sift.format_version = '2.3';
CREATE UNIQUE INDEX ix_f23_uniq_buf_v8 ON caps_v8 USING sift_col (id) INCLUDE (entity_id, cat_id, metric)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
CREATE UNIQUE INDEX ix_f23_uniq_stream_v8 ON caps_stream_v8 USING sift_col (id) INCLUDE (entity_id, cat_id, metric, payload)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
SET sift.format_version = '2.1';
CREATE UNIQUE INDEX ix_f21_uniq_buf_v8 ON caps_v8 USING sift_col (id) INCLUDE (entity_id, cat_id, metric)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
CREATE UNIQUE INDEX ix_f21_uniq_stream_v8 ON caps_stream_v8 USING sift_col (id) INCLUDE (entity_id, cat_id, metric, payload)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
RESET sift.format_version;

-- 7. Derived rollup (SEC_PREAGG_ROLLUP): v5-only, mixed (v5 rollup + v8 part), and v8-both
CREATE INDEX ix_der_rollup_v5 ON caps_v5 USING sift_preagg (cat_id)
WITH (measures = 'sum(metric), min(metric)', granularity = 'part');
CREATE INDEX ix_der_rollup_mixed ON caps_v5 USING sift_preagg (entity_id, cat_id)
WITH (measures = 'sum(metric), min(metric)', granularity = 'part');
CREATE INDEX ix_der_rollup_v8 ON caps_v8 USING sift_preagg (entity_id, cat_id)
WITH (measures = 'sum(metric), min(metric)', granularity = 'part');

-- 8. Embedded derived list (SEC_DERIVED_LIST) cross-path: buffered (< 512 KiB) vs streamed (> 512 KiB)
CREATE TABLE dl_entities (id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE dl_rules (id int PRIMARY KEY, kind text NOT NULL, raw text NOT NULL, mapped text NOT NULL);
INSERT INTO dl_entities VALUES (1, 'small'), (2, 'wide');
INSERT INTO dl_rules
SELECT i, 'small', 'r' || i, 'c' || i FROM generate_series(1, 4) i
UNION ALL
SELECT 100 + i, 'wide', 'w' || i, 'm' || i FROM generate_series(1, 40) i;
CREATE INDEX dl_entities_journal ON dl_entities USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dl_rules_journal ON dl_rules USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dl_rules_probe ON dl_rules (kind, raw);

CREATE TABLE dl_buf_v5 (id int NOT NULL, entity_id int NOT NULL, doc jsonb NOT NULL);
INSERT INTO dl_buf_v5
SELECT i, 1, jsonb_build_object('items', jsonb_build_array(jsonb_build_object('raw', 'r' || (1 + (i % 4)), 'amount', (i % 10) + 1)))
FROM generate_series(1, 320) i;
CREATE UNIQUE INDEX ix_dl_buf_v5 ON dl_buf_v5 USING sift_col (id) INCLUDE (entity_id, doc)
WITH (key_order = 'id', paths = 'doc.items[]{raw astext, amount float8}',
      list_lookup = 'doc.items: entity_id -> dl_entities(id, kind) | dl_rules(kind, raw=raw) -> (mapped)');

CREATE TABLE dl_stream_v5 (id int NOT NULL, entity_id int NOT NULL, doc jsonb NOT NULL, payload text NOT NULL);
INSERT INTO dl_stream_v5
SELECT i, 1, jsonb_build_object('items', jsonb_build_array(jsonb_build_object('raw', 'r' || (1 + (i % 4)), 'amount', (i % 10) + 1))),
       md5(i::text) || md5((i * 7)::text) || md5((i * 13)::text) || md5((i * 29)::text)
FROM generate_series(1, 6000) i;
CREATE UNIQUE INDEX ix_dl_stream_v5 ON dl_stream_v5 USING sift_col (id) INCLUDE (entity_id, doc, payload)
WITH (key_order = 'id', paths = 'doc.items[]{raw astext, amount float8}',
      list_lookup = 'doc.items: entity_id -> dl_entities(id, kind) | dl_rules(kind, raw=raw) -> (mapped)');

CREATE TABLE dl_buf_v8 (id int NOT NULL, entity_id int NOT NULL, doc jsonb NOT NULL);
INSERT INTO dl_buf_v8
SELECT i, 2, jsonb_build_object('items', jsonb_build_array(jsonb_build_object('raw', 'w' || (1 + ((i * 13) % 40)), 'amount', (i % 10) + 1)))
FROM generate_series(1, 640) i;
CREATE UNIQUE INDEX ix_dl_buf_v8 ON dl_buf_v8 USING sift_col (id) INCLUDE (entity_id, doc)
WITH (key_order = 'id', paths = 'doc.items[]{raw astext, amount float8}',
      list_lookup = 'doc.items: entity_id -> dl_entities(id, kind) | dl_rules(kind, raw=raw) -> (mapped)');

CREATE TABLE dl_stream_v8 (id int NOT NULL, entity_id int NOT NULL, doc jsonb NOT NULL, payload text NOT NULL);
INSERT INTO dl_stream_v8
SELECT i, 2, jsonb_build_object('items', jsonb_build_array(jsonb_build_object('raw', 'w' || (1 + ((i * 13) % 40)), 'amount', (i % 10) + 1))),
       md5(i::text) || md5((i * 7)::text) || md5((i * 13)::text) || md5((i * 29)::text)
FROM generate_series(1, 6000) i;
CREATE UNIQUE INDEX ix_dl_stream_v8 ON dl_stream_v8 USING sift_col (id) INCLUDE (entity_id, doc, payload)
WITH (key_order = 'id', paths = 'doc.items[]{raw astext, amount float8}',
      list_lookup = 'doc.items: entity_id -> dl_entities(id, kind) | dl_rules(kind, raw=raw) -> (mapped)');
RESET sift.test_limits;

-- Verify decoded PAG2 version matches capability bits 46, 47, 52 and section_flags across every path
SELECT r.*
FROM unnest(ARRAY[
	'ix_inline_v5',
	'ix_buf_v5',
	'ix_der_v5',
	'ix_der_v8',
	'ix_der_rollup_v5',
	'ix_der_rollup_mixed',
	'ix_der_rollup_v8',
	'ix_uniq_buf_v8',
	'ix_uniq_stream_v8',
	'ix_uniq_stream_v5',
	'ix_f23_uniq_buf_v8',
	'ix_f23_uniq_stream_v8',
	'ix_f21_uniq_buf_v8',
	'ix_f21_uniq_stream_v8'
]::regclass[]) u,
LATERAL pg_temp.check_caps_contract(u) r;

-- Verify SEC_PREAGG_ROLLUP section versions directly
SELECT u::text AS idx, s.sec_tag, s.version, s.soa_bytes > 0 AS has_soa
FROM unnest(ARRAY['ix_der_rollup_v5', 'ix_der_rollup_mixed', 'ix_der_rollup_v8']::regclass[]) u,
LATERAL sift._test_f2_preagg_soa_info(u) s
ORDER BY idx, s.sec_tag;

-- Verify embedded SEC_DERIVED_LIST (tag 528) buffered vs streamed parity on bits 46/47/52, hdr_ver, section_flags
SELECT u::text AS idx,
       c.major || '.' || c.minor AS fmt,
       (c.compat & (1::int8 << 46)) <> 0 AS b46_soa,
       (c.compat & (1::int8 << 47)) <> 0 AS b47_cmp,
       (c.compat & (1::int8 << 52)) <> 0 AS b52_cnt,
       EXISTS (SELECT 1 FROM pg_temp.blocked_sec_info(u) b WHERE b.tag = 528 AND b.raw_len > 0) AS has_dl,
       pg_relation_size(u) > 524288 AS streamed_gt_512k,
       m.hdr_ver,
       m.sec_flags,
       (SELECT count(*) FROM sift.check(u, true)) AS chk_err
FROM unnest(ARRAY['ix_dl_buf_v5', 'ix_dl_stream_v5', 'ix_dl_buf_v8', 'ix_dl_stream_v8']::regclass[]) u,
LATERAL pg_temp.meta_caps(u) c,
LATERAL (SELECT max(hdr_version) AS hdr_ver, max(section_flags) AS sec_flags FROM pg_temp.part_meta(u)) m;

-- Verify embedded derived-list decoded totals match heap on both buffered and streamed paths
SELECT
	(SELECT count(DISTINCT cat) = 4 AND sum(facts) = 320 FROM pg_temp.derived_list_rows('ix_dl_buf_v5') WHERE current) AS dl_buf_v5_ok,
	(SELECT count(DISTINCT cat) = 4 AND sum(facts) = 6000 FROM pg_temp.derived_list_rows('ix_dl_stream_v5') WHERE current) AS dl_stream_v5_ok,
	(SELECT count(DISTINCT cat) = 40 AND sum(facts) = 640 FROM pg_temp.derived_list_rows('ix_dl_buf_v8') WHERE current) AS dl_buf_v8_ok,
	(SELECT count(DISTINCT cat) = 40 AND sum(facts) = 6000 FROM pg_temp.derived_list_rows('ix_dl_stream_v8') WHERE current) AS dl_stream_v8_ok;

-- End-to-end SQL query parity against stock PostgreSQL heap scans
SELECT sift_helpers.f2_same('SELECT entity_id, cat_id, sum(metric), count(*) FROM caps_tiny GROUP BY entity_id, cat_id') AS tiny_parity_ok,
       sift_helpers.f2_same('SELECT entity_id, cat_id, sum(metric), count(*) FROM caps_v5 GROUP BY entity_id, cat_id') AS v5_parity_ok,
       sift_helpers.f2_same('SELECT entity_id, cat_id, sum(metric), count(*) FROM caps_v8 WHERE entity_id BETWEEN 10 AND 20 GROUP BY entity_id, cat_id') AS v8_parity_ok,
       sift_helpers.f2_same('SELECT entity_id, cat_id, sum(metric), count(*) FROM caps_stream_v8 WHERE entity_id BETWEEN 10 AND 20 GROUP BY entity_id, cat_id') AS stream_v8_parity_ok,
       sift_helpers.f2_same('SELECT entity_id, cat_id, sum(metric), count(*) FROM caps_stream_v5 WHERE entity_id BETWEEN 10 AND 20 GROUP BY entity_id, cat_id') AS stream_v5_parity_ok;

DROP TABLE caps_tiny, caps_v5, caps_v8, caps_stream_v8, caps_stream_v5,
           dl_buf_v5, dl_stream_v5, dl_buf_v8, dl_stream_v8, dl_entities, dl_rules;
DROP EXTENSION pg_sift_helpers, pg_sift_test, pg_sift;
