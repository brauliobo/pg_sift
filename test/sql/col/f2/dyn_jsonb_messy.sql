-- Format 2.1 Dynamic JSONB & SEC_VARIANT_EXC removal test:
-- 1. Exercises per-part automatic dynamic JSONB shredding over 2,000+ distinct keys with
--    mixed types (int64 + text + bool + object) and >4 KB (10 KB) blobs without static DDL paths:
--    verifies promotion, zero 2x duplication, exact JSONB reconstruction, and active zone + bloom skip pruning.
-- 2. Exercises Format 2.1 sift_col on messy mixed-type + 10 KB blob JSONB documents:
--    verifies exact heap parity, active pruning, and S3/file:// tiering stays enabled (no SEC_VARIANT_EXC nuclear exclusion).
-- 3. Exercises real persisted SEC_DYN_JSONB inside a Format 2.1 sift_table (NO static paths),
--    verifying SIFT_PART_F21_DYN_JSONB, SIFT_F21_DYN_JSONB metapage compat bit, SiftF2PartPin
--    deserialization via sift_f2_pin_dyn(), active zone/skip pruning, and sift.check() = 0.
-- 4. Keeps SEC_DYN_JSONB and its zone/skip pruning on sift_table parts written by streaming hybrid
--    compaction (SEC_GRANULES filled granule by granule), with a Format 2.0 control that stays without it.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
\set VERBOSITY terse
SET sift.format_version = '2.1';
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION dyn_jsonb_roundtrip(
	docs jsonb[], max_subcols int4, granule_rows int4,
	probe_key text, probe_lo int8, probe_hi int8, probe_val int8, probe_str text)
RETURNS TABLE(
	n_distinct_keys int4, n_subcols int4, mixed_type_subcols int4, blob_values int4,
	raw_input_bytes int8, subcol_bytes int8, residual_bytes int8, wire_bytes int8,
	reconstructed_ok bool, zone_pruned_granules int4, skip_pruned_granules int4)
AS 'pg_sift', 'sift_test_dyn_jsonb_roundtrip' LANGUAGE C STRICT;

CREATE FUNCTION part_dyn_inspect(
	rel regclass, probe_key text, probe_lo int8, probe_hi int8, probe_val int8, probe_str text)
RETURNS TABLE(
	n_dyn_parts int4, total_rows int4, max_subcols int4, max_distinct_keys int4,
	mixed_subcols int4, blob_values int4, subcol_bytes int8, residual_bytes int8,
	zone_pruned int4, skip_i64_pruned int4, skip_str_pruned int4, recon_ok bool)
AS 'pg_sift', 'sift_test_part_dyn_inspect' LANGUAGE C STRICT;

CREATE FUNCTION meta_compat_flags(rel regclass) RETURNS int8
AS 'pg_sift', 'sift_test_meta_compat_flags' LANGUAGE C STRICT;

-- Part 1: 2,000+ distinct dynamic keys, mixed types on "score" & "tag", and 10 KB blobs on "payload"
WITH docs AS (
	SELECT array_agg(
		jsonb_build_object(
			'entity_id', i,
			'score', CASE WHEN i % 17 = 0 THEN to_jsonb('mixed_text_' || i)
			              WHEN i % 29 = 0 THEN to_jsonb(true)
			              ELSE to_jsonb(i * 10) END,
			'tag', CASE WHEN i % 11 = 0 THEN to_jsonb(i)
			            ELSE to_jsonb('cat_' || (i % 8)) END,
			'payload', CASE WHEN i % 40 = 0 THEN to_jsonb(repeat('X', 10240))
			                ELSE to_jsonb('small_' || i) END,
			'dyn_' || ((i * 7) % 2000), i,
			'dyn_' || (((i * 7) + 1) % 2000), 'v' || i,
			'dyn_' || (((i * 7) + 2) % 2000), (i % 2 = 0),
			'dyn_' || (((i * 7) + 3) % 2000), i * 3,
			'dyn_' || (((i * 7) + 4) % 2000), 'w' || (i % 50),
			'dyn_' || (((i * 7) + 5) % 2000), i + 100,
			'dyn_' || (((i * 7) + 6) % 2000), 'u' || (i % 31),
			'dyn_' || (((i * 7) + 7) % 2000), i % 97
		) ORDER BY i
	) AS arr
	FROM generate_series(1, 320) i
)
SELECT
	r.n_distinct_keys >= 2000 AS handles_2000_keys,
	r.n_subcols >= 64 AS promoted_dyn_subcols,
	r.mixed_type_subcols >= 2 AS tracked_mixed_types,
	r.blob_values = 8 AS stored_10kb_blobs,
	(r.subcol_bytes + r.residual_bytes) < (r.raw_input_bytes * 2) AS no_2x_duplication,
	r.wire_bytes > 0 AS wire_serialized,
	r.reconstructed_ok AS exact_jsonb_roundtrip,
	r.zone_pruned_granules >= 3 AS zone_pruning_active_with_mixed_and_blobs,
	r.skip_pruned_granules >= 3 AS skip_pruning_active_with_mixed_and_blobs
FROM docs,
LATERAL dyn_jsonb_roundtrip(docs.arr, 128, 64, 'score', 2900, 3100, 999999, 'missing_tag') r;

-- Part 2: Format 2.1 sift_col with messy mixed-type JSONB + 10 KB blobs:
--   exact answers, pruning active, AND S3/file:// tiering succeeds (no SEC_VARIANT_EXC nuclear skip!)
SELECT current_setting('data_directory') || '/sift_tier_dyn_jsonb_messy' AS tierdir \gset
\set mk 'cat >/dev/null && rm -rf ' :tierdir ' && mkdir -p ' :tierdir
COPY (SELECT 1) TO PROGRAM :'mk';

CREATE TABLE facts_jsonb (
	id int PRIMARY KEY,
	event_date timestamp NOT NULL,
	dims jsonb NOT NULL
);

INSERT INTO facts_jsonb
SELECT
	i,
	timestamp '2020-01-01' + i * interval '1 hour',
	jsonb_build_object(
		'metric', CASE WHEN i % 50 = 0 THEN to_jsonb('bad_num_' || i) ELSE to_jsonb(i) END,
		'region', CASE WHEN i % 100 = 0 THEN to_jsonb(repeat('B', 10240)) ELSE to_jsonb('r' || (i % 10)) END,
		'k_' || (i % 2000), i
	)
FROM generate_series(1, 3000) i;

CREATE INDEX facts_jsonb_col ON facts_jsonb USING sift_col (id, event_date, dims)
WITH (paths = 'dims.metric int4, dims.region text');

-- Verify mixed-type numeric & >4 KB blob string predicates stay exact vs heap
SELECT sift_helpers.f2_same($$SELECT id FROM facts_jsonb WHERE dims->>'region' = 'r3' AND id BETWEEN 100 AND 1500$$) AS region_eq_same;
SELECT sift_helpers.f2_same($$SELECT count(*) FROM facts_jsonb WHERE (dims->>'metric') ~ '^[0-9]+$' AND (dims->>'metric')::int > 2900$$) AS metric_range_same;
SELECT sift_helpers.f2_same($$SELECT id FROM facts_jsonb WHERE dims->>'region' = 'r9' AND length(dims->>'region') < 100$$) AS short_region_same;
SELECT sift_helpers.f2_same($$SELECT count(*) FROM facts_jsonb WHERE length(dims->>'region') > 5000$$) AS blob_count_same;

-- Tier the Format 2.1 index containing mixed types + 10 KB blobs to file:// store
SELECT sift.set_tier_policy('facts_jsonb_col', 'file://' || :'tierdir', '30 days') AS policy_set;
VACUUM facts_jsonb;

SELECT count(*) >= 1 AS tiered_despite_mixed_and_blobs,
       bool_and(relation = 'facts_jsonb_col'::regclass) AS right_relation
FROM sift.tier_status;

-- Queries over tiered Format 2.1 parts remain exact and sift.check passes cleanly
SELECT sift_helpers.f2_same($$SELECT id FROM facts_jsonb WHERE dims->>'region' = 'r3' AND id BETWEEN 100 AND 1500$$) AS tiered_region_eq_same;
SELECT sift_helpers.f2_same($$SELECT count(*) FROM facts_jsonb WHERE length(dims->>'region') > 5000$$) AS tiered_blob_count_same;
SELECT count(*) AS check_errors FROM sift.check('facts_jsonb_col', true);

-- Part 3: Persisted SEC_DYN_JSONB inside a real Format 2.1 sift_table (no static paths!)
-- 4,096 rows with f2_granule_rows=256 (16 granules), mixed-type rows and 10 KB blobs in a subset of granules.
SET sift.test_limits = 'f2_granule_rows=256';
CREATE TABLE docs_dyn (
	id int PRIMARY KEY,
	dims jsonb NOT NULL
) USING sift_table;

INSERT INTO docs_dyn
SELECT
	i,
	jsonb_build_object(
		'score', CASE WHEN i <= 1024 AND i % 17 = 0 THEN to_jsonb('mixed_' || i)
		              WHEN i <= 1024 AND i % 29 = 0 THEN to_jsonb(true)
		              ELSE to_jsonb(i * 10) END,
		'tag', CASE WHEN i % 11 = 0 THEN to_jsonb(i) ELSE to_jsonb('cat_' || (i % 8)) END,
		'blob', CASE WHEN i <= 1200 AND i % 80 = 0 THEN to_jsonb(repeat('Z', 10240)) ELSE to_jsonb('s' || i) END,
		'k_' || ((i * 7) % 2000), i,
		'k_' || (((i * 7) + 1) % 2000), 'v' || i
	)
FROM generate_series(1, 4096) i;

SELECT sift.promote('docs_dyn') >= 0 AS docs_dyn_promoted;
ANALYZE docs_dyn;
RESET sift.test_limits;

SELECT (meta_compat_flags('docs_dyn') & 1024) = 1024 AS has_f21_dyn_jsonb_compat,
       bool_and(hdr_version = 2 AND (fmt21_flags & 2) = 2 AND desc_f21) AS all_parts_have_dyn_jsonb
FROM sift._test_f2_part_versions('docs_dyn');

SELECT
	d.n_dyn_parts >= 1 AS persisted_dyn_parts,
	d.total_rows = 4096 AS dyn_rows_exact,
	d.max_distinct_keys >= 2000 AS dyn_part_2000_keys,
	d.max_subcols >= 32 AS dyn_part_subcols,
	d.mixed_subcols >= 2 AS dyn_part_mixed,
	d.blob_values = 15 AS dyn_part_10kb_blobs,
	d.subcol_bytes > 0 AND d.residual_bytes > 0 AS dyn_part_split_storage,
	d.zone_pruned > 0 AS dyn_part_zone_pruning,
	d.skip_i64_pruned > 0 AND d.skip_str_pruned > 0 AS dyn_part_skip_pruning,
	d.recon_ok AS dyn_part_recon_ok
FROM part_dyn_inspect('docs_dyn', 'score', 900000, 999999, 999999, 'missing_tag') d;

-- Real SQL execution proof: ad-hoc JSONB predicates on unshredded docs_dyn prune granules via SEC_DYN_JSONB
CREATE FUNCTION check_dyn_sql(label text, q text, expect_zone bool, expect_skip bool)
RETURNS TABLE (case_name text, uses_sift bool, zone_ok bool, skip_ok bool, diff_rows bigint)
LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
	z_pruned bigint;
	s_pruned bigint;
BEGIN
	case_name := label;
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	WITH RECURSIVE nodes(n) AS (
		SELECT plan->0->'Plan'
		UNION ALL
		SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
	)
	SELECT
		bool_or(COALESCE(n->>'Custom Plan Provider', '') ~ '^Sift '),
		COALESCE(sum((n->'Sift'->'Granules'->>'Pruned By Zone Map')::bigint), 0),
		COALESCE(sum((n->'Sift'->'Granules'->>'Pruned By Skip Index')::bigint), 0)
	INTO uses_sift, z_pruned, s_pruned
	FROM nodes;

	zone_ok := (NOT expect_zone) OR z_pruned > 0;
	skip_ok := (NOT expect_skip) OR s_pruned > 0;

	EXECUTE 'CREATE TEMP TABLE _dyn_on AS ' || q;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _dyn_off AS ' || q;
	PERFORM set_config('sift.enable_agg', 'on', true);
	SELECT count(*) INTO diff_rows FROM (
		(SELECT * FROM _dyn_on EXCEPT ALL SELECT * FROM _dyn_off)
		UNION ALL
		(SELECT * FROM _dyn_off EXCEPT ALL SELECT * FROM _dyn_on)
	) d;
	DROP TABLE _dyn_on, _dyn_off;
	RETURN NEXT;
END $$;

SELECT * FROM check_dyn_sql(
	'sql_dyn_score_typeof_and_gt',
	$q$SELECT count(*) FROM docs_dyn WHERE jsonb_typeof(dims->'score') = 'number' AND (dims->>'score')::bigint > 38000$q$,
	true, false
);
SELECT * FROM check_dyn_sql(
	'sql_dyn_score_case_gt',
	$q$SELECT count(*) FROM docs_dyn WHERE CASE WHEN jsonb_typeof(dims->'score') = 'number' THEN (dims->>'score')::bigint END > 38000$q$,
	true, false
);
SELECT * FROM check_dyn_sql(
	'sql_dyn_tag_skip_eq',
	$q$SELECT count(*) FROM docs_dyn WHERE dims->>'tag' = 'missing_tag'$q$,
	false, true
);
SELECT * FROM check_dyn_sql(
	'sql_dyn_score_case_eq',
	$q$SELECT count(*) FROM docs_dyn WHERE CASE WHEN jsonb_typeof(dims->'score') = 'number' THEN (dims->>'score')::bigint END = 40960$q$,
	true, false
);

SELECT count(*), count(*) FILTER (WHERE length(dims->>'blob') > 5000) FROM docs_dyn;
SELECT count(*) AS docs_dyn_check_errors FROM sift.check('docs_dyn');

-- Part 4: SEC_DYN_JSONB survives streaming hybrid compaction of three disjoint promoted batches
SET sift.test_limits = 'f2_granule_rows=256';
CREATE TABLE docs_dyn_cmp (
	id int PRIMARY KEY,
	event_date timestamp NOT NULL,
	dims jsonb NOT NULL
) USING sift_table;

CREATE FUNCTION fill_dyn_cmp(rel regclass, lo int, hi int) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE format($i$INSERT INTO %s
	SELECT i, timestamp '2024-01-01' + i * interval '1 minute',
		jsonb_build_object(
			'score', CASE WHEN i <= 1024 AND i %% 17 = 0 THEN to_jsonb('mixed_' || i) ELSE to_jsonb(i * 10) END,
			'tag', CASE WHEN i %% 11 = 0 THEN to_jsonb(i) ELSE to_jsonb('cat_' || (i %% 8)) END,
			'blob', CASE WHEN i %% 160 = 0 THEN to_jsonb(repeat('Z', 10240)) ELSE to_jsonb('s' || i) END,
			'k_' || ((i * 7) %% 1500), i,
			'k_' || (((i * 7) + 1) %% 1500), 'v' || i)
	FROM generate_series(%s, %s) i$i$, rel, lo, hi);
	PERFORM sift.promote(rel);
END $$;

SELECT fill_dyn_cmp('docs_dyn_cmp', 1, 1536);
SELECT fill_dyn_cmp('docs_dyn_cmp', 1537, 3072);
SELECT fill_dyn_cmp('docs_dyn_cmp', 3073, 4608);
SELECT sift._test_f2_compact_stats(true) IS NOT NULL AS cmp_stats_reset;
VACUUM (FREEZE) docs_dyn_cmp;
DELETE FROM docs_dyn_cmp WHERE id % 97 = 0;
VACUUM (FREEZE) docs_dyn_cmp;
SELECT sift.merge('docs_dyn_cmp', true) IS NOT NULL AS cmp_merged;
SELECT calls > 0 AND granules_copied > 0 AS cmp_hybrid_passthrough FROM sift._test_f2_compact_stats();
ANALYZE docs_dyn_cmp;
RESET sift.test_limits;

SELECT count(*) >= 1 AS cmp_has_parts,
       bool_and(hdr_version = 2 AND (fmt21_flags & 2) = 2) AS cmp_parts_keep_dyn_jsonb
FROM sift._test_f2_part_versions('docs_dyn_cmp');

SELECT * FROM check_dyn_sql(
	'cmp_dyn_score_typeof_and_gt',
	$q$SELECT count(*) FROM docs_dyn_cmp WHERE jsonb_typeof(dims->'score') = 'number' AND (dims->>'score')::bigint > 44000$q$,
	true, false
);
SELECT * FROM check_dyn_sql(
	'cmp_dyn_tag_skip_eq',
	$q$SELECT count(*) FROM docs_dyn_cmp WHERE dims->>'tag' = 'missing_tag'$q$,
	false, true
);
SELECT count(*), count(*) FILTER (WHERE length(dims->>'blob') > 5000) FROM docs_dyn_cmp;
SELECT count(*) AS docs_dyn_cmp_check_errors FROM sift.check('docs_dyn_cmp');

SET sift.format_version = '2.0';
SET sift.test_limits = 'f2_granule_rows=256';
CREATE TABLE docs_dyn_cmp20 (
	id int PRIMARY KEY,
	event_date timestamp NOT NULL,
	dims jsonb NOT NULL
) USING sift_table;
SELECT fill_dyn_cmp('docs_dyn_cmp20', 1, 1536);
SELECT fill_dyn_cmp('docs_dyn_cmp20', 1537, 3072);
DELETE FROM docs_dyn_cmp20 WHERE id % 97 = 0;
VACUUM (FREEZE) docs_dyn_cmp20;
SELECT sift.merge('docs_dyn_cmp20', true) IS NOT NULL AS cmp20_merged;
RESET sift.test_limits;
SELECT count(*) >= 1 AS cmp20_has_parts,
       bool_and(fmt21_flags = 0) AS cmp20_parts_no_dyn_jsonb
FROM sift._test_f2_part_versions('docs_dyn_cmp20');
SELECT sift_helpers.f2_same($$SELECT id FROM docs_dyn_cmp20 WHERE dims->>'tag' = 'cat_3' AND id < 2000$$) AS cmp20_same;
SELECT count(*) AS docs_dyn_cmp20_check_errors FROM sift.check('docs_dyn_cmp20');
SET sift.format_version = '2.1';

DROP TABLE docs_dyn_cmp, docs_dyn_cmp20;
DROP FUNCTION fill_dyn_cmp(regclass, int, int);
DROP FUNCTION check_dyn_sql(text, text, bool, bool);
DROP TABLE docs_dyn, facts_jsonb;
\set rm 'cat >/dev/null && rm -rf ' :tierdir
COPY (SELECT 1) TO PROGRAM :'rm';
DROP FUNCTION meta_compat_flags(regclass);
DROP FUNCTION part_dyn_inspect(regclass, text, int8, int8, int8, text);
DROP FUNCTION dyn_jsonb_roundtrip(jsonb[], int4, int4, text, int8, int8, int8, text);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
