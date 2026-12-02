-- Format-2 unnest & jsonb_path_exists regression coverage for:
-- 1. H3: dynamic sizing of SiftF2PullSpec / UnRun past 16 columns, 16 key masks,
--    and 4 array/map groups (both sift_col index and sift_table) with 0 runtime
--    abort and exact parity vs sift.enable_agg = off.
-- 2. T4-1: zero eager pre-scan disk reads in xtest_open, per-granule fallback on
--    overflow / col_delta / live L0 staged rows (SIMD dict-bitmask stays active on
--    clean granules), per-test opt-in beside non-xtest OR predicates, and
--    multi-conjunct AND jsonb_path_exists on the same stream.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

-- =============================================================================
-- Part 1 (H3): Wide unnest and row tests (>16 cols, >16 masks, >4 groups)
-- =============================================================================

CREATE TABLE wide_facts (
	id int PRIMARY KEY,
	grp int NOT NULL,
	c01 int NOT NULL, c02 int NOT NULL, c03 int NOT NULL, c04 int NOT NULL,
	c05 int NOT NULL, c06 int NOT NULL, c07 int NOT NULL, c08 int NOT NULL,
	c09 int NOT NULL, c10 int NOT NULL, c11 int NOT NULL, c12 int NOT NULL,
	c13 int NOT NULL, c14 int NOT NULL, c15 int NOT NULL, c16 int NOT NULL,
	c17 int NOT NULL, c18 int NOT NULL,
	doc jsonb,
	items jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO wide_facts
SELECT i,
       i % 4,
       (i + 1) % 7,  (i + 2) % 7,  (i + 3) % 7,  (i + 4) % 7,
       (i + 5) % 7,  (i + 6) % 7,  (i + 7) % 11, (i + 8) % 11,
       (i + 9) % 11, (i + 10) % 11,(i + 11) % 13,(i + 12) % 13,
       (i + 13) % 13,(i + 14) % 13,(i + 15) % 17,(i + 16) % 17,
       (i + 17) % 17,(i + 18) % 17,
       jsonb_strip_nulls(jsonb_build_object(
           'k01', CASE WHEN i % 2 = 0 THEN i % 5 END,
           'k02', CASE WHEN i % 3 = 0 THEN i % 5 END,
           'k03', CASE WHEN i % 4 = 0 THEN i % 5 END,
           'k04', CASE WHEN i % 5 = 0 THEN i % 5 END,
           'k05', CASE WHEN i % 2 = 1 THEN i % 5 END,
           'k06', CASE WHEN i % 3 = 1 THEN i % 5 END,
           'k07', CASE WHEN i % 4 = 1 THEN i % 5 END,
           'k08', CASE WHEN i % 5 = 1 THEN i % 5 END,
           'k09', CASE WHEN i % 6 = 0 THEN i % 5 END,
           'k10', CASE WHEN i % 6 = 1 THEN i % 5 END,
           'k11', CASE WHEN i % 6 = 2 THEN i % 5 END,
           'k12', CASE WHEN i % 6 = 3 THEN i % 5 END,
           'k13', CASE WHEN i % 7 = 0 THEN i % 5 END,
           'k14', CASE WHEN i % 7 = 1 THEN i % 5 END,
           'k15', CASE WHEN i % 7 = 2 THEN i % 5 END,
           'k16', CASE WHEN i % 7 = 3 THEN i % 5 END,
           'k17', CASE WHEN i % 7 = 4 THEN i % 5 END,
           'k18', CASE WHEN i % 7 = 5 THEN i % 5 END,
           'm1', jsonb_build_object('v', (i % 9) + 0.5),
           'm2', jsonb_build_object('v', (i % 8) + 1.0),
           'm3', jsonb_build_object('v', (i % 7) + 1.5),
           'm4', jsonb_build_object('v', (i % 6) + 2.0),
           'm5', jsonb_build_object('v', (i % 5) + 2.5)
       )),
       CASE i % 6
            WHEN 0 THEN NULL
            WHEN 1 THEN '[]'::jsonb
            WHEN 2 THEN '[{"kind": "a", "qty": 1, "tag": "x"}, {"kind": "b", "qty": 4, "tag": "y"}]'::jsonb
            WHEN 3 THEN '[{"kind": "a", "qty": 5, "tag": "x"}]'::jsonb
            WHEN 4 THEN '[{"kind": "b", "qty": 2, "tag": "z"}]'::jsonb
            ELSE        '[{"kind": "c", "qty": 3, "tag": "x"}, {"kind": "a", "qty": 2, "tag": "y"}]'::jsonb
       END
FROM generate_series(1, 300) i;

CREATE INDEX wide_facts_col ON wide_facts USING sift_col (
	id, grp,
	c01, c02, c03, c04, c05, c06, c07, c08, c09, c10, c11, c12, c13, c14, c15, c16, c17, c18,
	doc, items
) WITH (
	key_order = 'grp, id',
	paths = 'doc.k01 int4, doc.k02 int4, doc.k03 int4, doc.k04 int4, doc.k05 int4, doc.k06 int4, doc.k07 int4, doc.k08 int4, doc.k09 int4, doc.k10 int4, doc.k11 int4, doc.k12 int4, doc.k13 int4, doc.k14 int4, doc.k15 int4, doc.k16 int4, doc.k17 int4, doc.k18 int4, doc.m1.* float8, doc.m2.* float8, doc.m3.* float8, doc.m4.* float8, doc.m5.* float8, items[]{kind text, qty int4, tag text}'
);
VACUUM (FREEZE, ANALYZE) wide_facts;

CREATE TABLE wide_tbl (
	id int NOT NULL,
	grp int NOT NULL,
	c01 int NOT NULL, c02 int NOT NULL, c03 int NOT NULL, c04 int NOT NULL,
	c05 int NOT NULL, c06 int NOT NULL, c07 int NOT NULL, c08 int NOT NULL,
	c09 int NOT NULL, c10 int NOT NULL, c11 int NOT NULL, c12 int NOT NULL,
	c13 int NOT NULL, c14 int NOT NULL, c15 int NOT NULL, c16 int NOT NULL,
	c17 int NOT NULL, c18 int NOT NULL,
	items jsonb
) USING sift_table;
SELECT sift.table_set_paths('wide_tbl', 'items', 'items[]{kind text, qty int4}');
INSERT INTO wide_tbl
SELECT id, grp,
       c01, c02, c03, c04, c05, c06, c07, c08, c09, c10, c11, c12, c13, c14, c15, c16, c17, c18,
       items
FROM wide_facts;
ANALYZE wide_tbl;

CREATE FUNCTION pg_temp.check_agg(label text, q text)
RETURNS TABLE (
	case_name text,
	provider text,
	reread bigint,
	bufs bigint,
	parity bool
) LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
	node jsonb;
	a jsonb;
	b jsonb;
BEGIN
	case_name := label;
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	SELECT n INTO node FROM jsonb_path_query(plan, '$.** ? (exists(@."Custom Plan Provider"))') n LIMIT 1;
	provider := coalesce(node->>'Custom Plan Provider', 'PG');
	reread := coalesce((node->>'Rows Reread From Heap')::bigint, 0);
	bufs := coalesce((plan->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
	      + coalesce((plan->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO b;
	RESET sift.enable_agg;
	parity := a IS NOT DISTINCT FROM b;
	RETURN NEXT;
END $$;

-- 1a. >16 columns (19 table columns) in LATERAL jsonb_to_recordset unnest
SELECT case_name, provider, reread, parity FROM pg_temp.check_agg('wide_19_cols_unnest', $q$
	SELECT f.grp,
	       sum(f.c01) AS s01, sum(f.c02) AS s02, sum(f.c03) AS s03, sum(f.c04) AS s04,
	       sum(f.c05) AS s05, sum(f.c06) AS s06, sum(f.c07) AS s07, sum(f.c08) AS s08,
	       sum(f.c09) AS s09, sum(f.c10) AS s10, sum(f.c11) AS s11, sum(f.c12) AS s12,
	       sum(f.c13) AS s13, sum(f.c14) AS s14, sum(f.c15) AS s15, sum(f.c16) AS s16,
	       sum(f.c17) AS s17, sum(f.c18) AS s18, sum(u.qty) AS sqty
	FROM wide_facts f
	CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS u(kind text, qty int4)
	GROUP BY f.grp
$q$);

-- 1b. >16 key-presence masks (18 masks + 19 cols) with LATERAL unnest
SELECT case_name, provider, reread, parity FROM pg_temp.check_agg('wide_18_masks_unnest', $q$
	SELECT f.grp,
	       count(*) FILTER (WHERE f.doc ? 'k01') AS m01,
	       count(*) FILTER (WHERE f.doc ? 'k02') AS m02,
	       count(*) FILTER (WHERE f.doc ? 'k03') AS m03,
	       count(*) FILTER (WHERE f.doc ? 'k04') AS m04,
	       count(*) FILTER (WHERE f.doc ? 'k05') AS m05,
	       count(*) FILTER (WHERE f.doc ? 'k06') AS m06,
	       count(*) FILTER (WHERE f.doc ? 'k07') AS m07,
	       count(*) FILTER (WHERE f.doc ? 'k08') AS m08,
	       count(*) FILTER (WHERE f.doc ? 'k09') AS m09,
	       count(*) FILTER (WHERE f.doc ? 'k10') AS m10,
	       count(*) FILTER (WHERE f.doc ? 'k11') AS m11,
	       count(*) FILTER (WHERE f.doc ? 'k12') AS m12,
	       count(*) FILTER (WHERE f.doc ? 'k13') AS m13,
	       count(*) FILTER (WHERE f.doc ? 'k14') AS m14,
	       count(*) FILTER (WHERE f.doc ? 'k15') AS m15,
	       count(*) FILTER (WHERE f.doc ? 'k16') AS m16,
	       count(*) FILTER (WHERE f.doc ? 'k17') AS m17,
	       count(*) FILTER (WHERE f.doc ? 'k18') AS m18,
	       sum(u.qty) AS sqty
	FROM wide_facts f
	CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS u(kind text, qty int4)
	GROUP BY f.grp
$q$);

-- 1b2. >16 key-presence masks (18 masks + 19 cols) with jsonb_path_exists row test
SELECT case_name, provider, reread, parity FROM pg_temp.check_agg('wide_18_masks_path_exists', $q$
	SELECT f.grp,
	       count(*) FILTER (WHERE f.doc ? 'k01') AS m01,
	       count(*) FILTER (WHERE f.doc ? 'k02') AS m02,
	       count(*) FILTER (WHERE f.doc ? 'k03') AS m03,
	       count(*) FILTER (WHERE f.doc ? 'k04') AS m04,
	       count(*) FILTER (WHERE f.doc ? 'k05') AS m05,
	       count(*) FILTER (WHERE f.doc ? 'k06') AS m06,
	       count(*) FILTER (WHERE f.doc ? 'k07') AS m07,
	       count(*) FILTER (WHERE f.doc ? 'k08') AS m08,
	       count(*) FILTER (WHERE f.doc ? 'k09') AS m09,
	       count(*) FILTER (WHERE f.doc ? 'k10') AS m10,
	       count(*) FILTER (WHERE f.doc ? 'k11') AS m11,
	       count(*) FILTER (WHERE f.doc ? 'k12') AS m12,
	       count(*) FILTER (WHERE f.doc ? 'k13') AS m13,
	       count(*) FILTER (WHERE f.doc ? 'k14') AS m14,
	       count(*) FILTER (WHERE f.doc ? 'k15') AS m15,
	       count(*) FILTER (WHERE f.doc ? 'k16') AS m16,
	       count(*) FILTER (WHERE f.doc ? 'k17') AS m17,
	       count(*) FILTER (WHERE f.doc ? 'k18') AS m18
	FROM wide_facts f
	WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "a")')
	GROUP BY f.grp
$q$);

-- 1c. >4 groups (1 unnest stream + 5 maps = 6 groups) in LATERAL unnest
SELECT case_name, provider, reread, parity FROM pg_temp.check_agg('wide_5_maps_unnest', $q$
	SELECT f.grp,
	       round(sum((f.doc->'m1'->>'v')::float8)::numeric, 2) AS sm1,
	       round(sum((f.doc->'m2'->>'v')::float8)::numeric, 2) AS sm2,
	       round(sum((f.doc->'m3'->>'v')::float8)::numeric, 2) AS sm3,
	       round(sum((f.doc->'m4'->>'v')::float8)::numeric, 2) AS sm4,
	       round(sum((f.doc->'m5'->>'v')::float8)::numeric, 2) AS sm5,
	       sum(u.qty) AS sqty
	FROM wide_facts f
	CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS u(kind text, qty int4)
	GROUP BY f.grp
$q$);

-- 1d. >16 cols AND >4 groups together with @> containment row test
SELECT case_name, provider, reread, parity FROM pg_temp.check_agg('wide_cols_and_maps_contains', $q$
	SELECT f.grp,
	       sum(f.c01) AS s01, sum(f.c02) AS s02, sum(f.c03) AS s03, sum(f.c04) AS s04,
	       sum(f.c05) AS s05, sum(f.c06) AS s06, sum(f.c07) AS s07, sum(f.c08) AS s08,
	       sum(f.c09) AS s09, sum(f.c10) AS s10, sum(f.c11) AS s11, sum(f.c12) AS s12,
	       sum(f.c13) AS s13, sum(f.c14) AS s14, sum(f.c15) AS s15, sum(f.c16) AS s16,
	       round(sum((f.doc->'m1'->>'v')::float8)::numeric, 2) AS sm1,
	       round(sum((f.doc->'m2'->>'v')::float8)::numeric, 2) AS sm2,
	       round(sum((f.doc->'m3'->>'v')::float8)::numeric, 2) AS sm3,
	       round(sum((f.doc->'m4'->>'v')::float8)::numeric, 2) AS sm4,
	       round(sum((f.doc->'m5'->>'v')::float8)::numeric, 2) AS sm5
	FROM wide_facts f
	WHERE f.items @> '[{"kind": "a"}]'::jsonb
	GROUP BY f.grp
$q$);

-- 1e. >16 columns on a sift_table (exercises ext_table.c dynamic sizing)
SELECT case_name, provider, reread, parity FROM pg_temp.check_agg('wide_table_19_cols_unnest', $q$
	SELECT f.grp,
	       sum(f.c01) AS s01, sum(f.c02) AS s02, sum(f.c03) AS s03, sum(f.c04) AS s04,
	       sum(f.c05) AS s05, sum(f.c06) AS s06, sum(f.c07) AS s07, sum(f.c08) AS s08,
	       sum(f.c09) AS s09, sum(f.c10) AS s10, sum(f.c11) AS s11, sum(f.c12) AS s12,
	       sum(f.c13) AS s13, sum(f.c14) AS s14, sum(f.c15) AS s15, sum(f.c16) AS s16,
	       sum(f.c17) AS s17, sum(f.c18) AS s18, sum(u.qty) AS sqty
	FROM wide_tbl f
	CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS u(kind text, qty int4)
	GROUP BY f.grp
$q$);

-- =============================================================================
-- Part 2 (T4-1): xtest zero pre-scan, per-granule fallback, per-test opt-in,
--                and compound multi-conjunct AND on the same stream
-- =============================================================================

SET sift.test_limits = 'f2_granule_rows=256';

CREATE TABLE xt_facts (
	id int PRIMARY KEY,
	grp int NOT NULL,
	bucket int NOT NULL,
	amount int NOT NULL,
	items jsonb,
	pad text NOT NULL
) WITH (autovacuum_enabled = false);

-- Granules 0..5 (grp 1..6, 256 rows each = 1536 rows): clean shredded granules
INSERT INTO xt_facts
SELECT (g - 1) * 256 + r,
       g,
       r % 4,
       r % 50,
       CASE r % 10
            WHEN 0 THEN NULL
            WHEN 1 THEN '[]'::jsonb
            WHEN 2 THEN '[{}]'::jsonb
            WHEN 3 THEN '[{"kind": null, "qty": null, "tag": null}]'::jsonb
            WHEN 4 THEN '[{"kind": "a", "qty": 5, "tag": "x"}, {"kind": "b", "qty": 3, "tag": "z"}]'::jsonb
            WHEN 5 THEN '[{"kind": "a", "qty": 2, "tag": "z"}]'::jsonb
            WHEN 6 THEN '[{"kind": "b", "qty": 5, "tag": "x"}]'::jsonb
            WHEN 7 THEN '[{"kind": "c", "qty": 6, "tag": "y"}, {"kind": "a", "qty": 5, "tag": "y"}]'::jsonb
            WHEN 8 THEN '[{"kind": null, "qty": 5, "tag": "x"}, {"kind": "b", "qty": 3, "tag": "x"}]'::jsonb
            ELSE        '[{"kind": "a", "qty": 5, "tag": "z"}, {"kind": "c", "qty": 1, "tag": "x"}]'::jsonb
       END,
       repeat('p', 400)
FROM generate_series(1, 6) g, generate_series(1, 256) r;

-- Granules 6..13 (grp 9, 8 * 256 = 2048 rows): overflow/poison granules
-- (non-string kind=99 sets SIFT_CHUNK_HAS_OVERFLOW on every granule in grp 9)
INSERT INTO xt_facts
SELECT 10000 + i,
       9,
       i % 4,
       i % 50,
       CASE i % 10
            WHEN 0 THEN '{"kind": "a", "qty": 5, "tag": "x"}'::jsonb
            WHEN 1 THEN '42'::jsonb
            WHEN 2 THEN '[{"kind": 99, "qty": 5, "tag": "x"}]'::jsonb
            WHEN 3 THEN '[{"kind": "a", "qty": "5", "tag": "x"}, 123]'::jsonb
            WHEN 4 THEN '[{"kind": "a", "qty": 5, "tag": "x"}]'::jsonb
            WHEN 5 THEN '[{"kind": "b", "qty": 3, "tag": "x"}]'::jsonb
            WHEN 6 THEN '[{"kind": null, "qty": 5, "tag": "y"}]'::jsonb
            WHEN 7 THEN '[]'::jsonb
            WHEN 8 THEN NULL
            ELSE        '[{"kind": "c", "qty": 6, "tag": "z"}]'::jsonb
       END,
       repeat('q', 400)
FROM generate_series(1, 2048) i;

CREATE INDEX xt_facts_col ON xt_facts USING sift_col (id, grp, bucket, amount, items)
WITH (
	key_order = 'grp, id',
	paths = 'items[]{kind text, qty int4, tag text}',
	track_changes = 'ctid'
);
VACUUM (FREEZE, ANALYZE) xt_facts;

-- Helper: run an agg query and inspect DEBUG1 xtest telemetry + parity + buffers
CREATE FUNCTION pg_temp.check_xtest(label text, q text)
RETURNS TABLE (
	case_name text,
	provider text,
	reread bigint,
	low_bufs bool,
	parity bool
) LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
	node jsonb;
	a jsonb;
	b jsonb;
	sift_bufs bigint;
	pg_bufs bigint;
BEGIN
	case_name := label;
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	SELECT n INTO node FROM jsonb_path_query(plan, '$.** ? (exists(@."Custom Plan Provider"))') n LIMIT 1;
	provider := coalesce(node->>'Custom Plan Provider', 'PG');
	reread := coalesce((node->>'Rows Reread From Heap')::bigint, 0);
	sift_bufs := coalesce((plan->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
	           + coalesce((plan->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	pg_bufs := coalesce((plan->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
	         + coalesce((plan->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO b;
	RESET sift.enable_agg;
	low_bufs := sift_bufs < pg_bufs;
	parity := a IS NOT DISTINCT FROM b;
	RETURN NEXT;
END $$;

-- 2a. Zero eager pre-scan disk reads on clean grp=1 (must NOT touch grp=9's 8 overflow granules)
-- Verify buffers on grp=1 are strictly smaller than reading the overflow granules (<= 25 blocks)
SELECT case_name, provider, reread, bufs < 25 AS no_eager_prescan, parity
FROM pg_temp.check_agg('xt_clean_grp1_no_prescan', $q$
	SELECT bucket,
	       count(*) AS total,
	       count(*) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind == "a")')) AS has_a,
	       count(*) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind != "a")')) AS has_ne_a
	FROM xt_facts
	WHERE grp = 1
	GROUP BY bucket
$q$);

-- 2b. Direct per-granule dict vs str fallback check via sift_test_f2_pull:
-- 6 clean granules use SVEC_DICT32, 8 overflow granules fall back to SVEC_STRVIEW (zero global bailout)
CREATE FUNCTION pg_temp.test_f2_pull(index regclass, mode text, hint bool, preds text[], group_att int4, children int4[], elem_preds text[],
	OUT a int8, OUT b int8, OUT c int8, OUT d int8, OUT fallback int8, OUT groups text, OUT partitions_skipped int8, OUT parts_skipped int8, OUT key_skipped int8,
	OUT zone_skipped int8, OUT elem_skipped int8, OUT elem_elided int8, OUT granules_read int8, OUT dict_granules int8, OUT str_granules int8, OUT child_chunks int8)
	RETURNS record AS '$libdir/pg_sift', 'sift_test_f2_pull' LANGUAGE C;
SELECT dict_granules >= 6 AS clean_used_dict,
       str_granules >= 8 AS overflow_fell_back
FROM pg_temp.test_f2_pull('xt_facts_col', 'codes', false, NULL, 5, ARRAY[0], NULL);

-- Now introduce live col_delta updates (on scalar amount in clean grp=1) AND live L0 staged rows (grp=10)
UPDATE xt_facts SET amount = amount + 10 WHERE id BETWEEN 1 AND 32;
INSERT INTO xt_facts
SELECT 20000 + i,
       10,
       i % 4,
       100 + i,
       CASE i % 6
            WHEN 0 THEN '[{"kind": "a", "qty": 5, "tag": "x"}]'::jsonb
            WHEN 1 THEN '[{"kind": "b", "qty": 3, "tag": "x"}]'::jsonb
            WHEN 2 THEN '[{"kind": "a", "qty": 5, "tag": "z"}]'::jsonb
            WHEN 3 THEN '[{"kind": 99, "qty": 5, "tag": "x"}]'::jsonb
            WHEN 4 THEN '[]'::jsonb
            ELSE        NULL
       END,
       repeat('s', 400)
FROM generate_series(1, 12) i;

-- 2c. Compound multi-conjunct AND jsonb_path_exists on the same stream across
-- clean + col_delta + overflow + live L0 staged rows
SELECT * FROM pg_temp.check_xtest('xt_compound_and_all_dml', $q$
	SELECT bucket,
	       count(*) AS total,
	       sum(amount) AS sum_amt,
	       count(*) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind == "a" && @.qty == 5 && @.tag != "z")')) AS and_3,
	       count(*) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind != "a" && @.qty == 3)')) AS and_ne_eq,
	       count(*) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind == "a" && @.qty >= 5)')) AS and_ge
	FROM xt_facts
	GROUP BY bucket
$q$);

-- 2d. Compound multi-conjunct AND in WHERE across clean + col_delta + overflow + L0 staged rows
SELECT * FROM pg_temp.check_xtest('xt_compound_and_where_dml', $q$
	SELECT grp, bucket, count(*) AS n, sum(amount) AS sum_amt
	FROM xt_facts
	WHERE jsonb_path_exists(items, '$[*] ? (@.kind == "a" && @.qty == 5 && @.tag != "z")')
	GROUP BY grp, bucket
$q$);

-- 2e. Per-test opt-in: xtest-eligible simple & multi-conjunct AND tests alongside a
-- non-xtest cross-field OR test on the same stream, with col_delta + L0 stage + overflow
SELECT * FROM pg_temp.check_xtest('xt_per_test_optin_mixed', $q$
	SELECT bucket,
	       count(*) AS total,
	       count(*) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind == "a" && @.qty == 5)')) AS optin_and,
	       count(*) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind != "b")')) AS optin_ne,
	       count(*) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind == "c" || @.qty == 6)')) AS fallback_or
	FROM xt_facts
	GROUP BY bucket
$q$);

-- 2f. Verify DEBUG1 telemetry confirms:
-- - per-test opt-in: active=2/3 (optin_and + optin_ne active while fallback_or falls back)
-- - per-granule dict-SIMD stays active on clean granules (dict_grans >= 6, str_grans >= 8)
--   despite live L0 staged rows + col_delta + overflow granules
SET client_min_messages = debug1;
SELECT count(*) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind == "a" && @.qty == 5)')) AS optin_and,
       count(*) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind != "b")')) AS optin_ne,
       count(*) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind == "c" || @.qty == 6)')) AS fallback_or
FROM xt_facts;
SET client_min_messages = warning;
RESET sift.test_limits;

DROP TABLE IF EXISTS xt_facts, wide_tbl, wide_facts;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
