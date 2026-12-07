-- Sift Window expansion: non-integer PARTITION BY keys (text, ICU collation, uuid, date, timestamp, timestamptz, numeric with NaN/scale equivalence, float4/float8 with -0.0/NaN/Inf, bool),
-- sliding & full frames (ROWS/RANGE/GROUPS, EXCLUDE CURRENT ROW/GROUP/TIES, empty frames), navigation & ranking functions (LAST_VALUE, NTH_VALUE, NTILE, PERCENT_RANK, CUME_DIST), and spill.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;

CREATE COLLATION IF NOT EXISTS win_nd_coll (provider = icu, locale = 'und-u-ks-level2', deterministic = false);

CREATE TABLE wf_t (
	id int PRIMARY KEY,
	p_txt text,
	p_icu text COLLATE "en-x-icu",
	p_nd text COLLATE win_nd_coll,
	p_bpchar char(4) COLLATE win_nd_coll,
	p_uuid uuid,
	p_date date,
	p_ts timestamp,
	p_tstz timestamptz,
	p_num numeric,
	p_f4 float4,
	p_f8 float8,
	p_bool bool,
	ord_f8 float8,
	ord_txt text,
	val int,
	nval int,
	sval text,
	uval uuid,
	bval bool
);

INSERT INTO wf_t
SELECT i,
	CASE WHEN i % 15 = 0 THEN NULL ELSE 'k' || (i % 7) END,
	CASE WHEN i % 15 = 0 THEN NULL ELSE 'K' || (i % 7) END,
	CASE WHEN i % 2 = 0 THEN 'abc' ELSE 'ABC' END,
	CASE WHEN i % 2 = 0 THEN 'abc' ELSE 'ABC' END,
	CASE WHEN i % 19 = 0 THEN NULL ELSE ('00000000-0000-0000-0000-' || lpad((i % 9)::text, 12, '0'))::uuid END,
	CASE WHEN i % 13 = 0 THEN NULL ELSE date '2026-01-01' + (i % 5) END,
	CASE WHEN i % 11 = 0 THEN NULL ELSE timestamp '2026-01-01' + ((i % 6) * interval '1 hour') END,
	CASE WHEN i % 17 = 0 THEN NULL ELSE timestamptz '2026-01-01 00:00Z' + ((i % 6) * interval '1 hour') END,
	CASE WHEN i % 23 = 0 THEN NULL WHEN i % 10 = 1 THEN 'NaN'::numeric WHEN i % 4 = 0 THEN 0.0 ELSE 0.00 END,
	CASE WHEN i % 21 = 0 THEN NULL WHEN i % 14 = 1 THEN 'NaN'::float4 WHEN i % 14 = 2 THEN 'Infinity'::float4 WHEN i % 2 = 0 THEN -0.0::float4 ELSE 0.0::float4 END,
	CASE WHEN i % 21 = 0 THEN NULL WHEN i % 14 = 1 THEN 'NaN'::float8 WHEN i % 14 = 2 THEN 'Infinity'::float8 WHEN i % 2 = 0 THEN -0.0::float8 ELSE 0.0::float8 END,
	CASE WHEN i % 12 = 0 THEN NULL ELSE (i % 2 = 0) END,
	CASE WHEN i % 9 = 0 THEN NULL WHEN i % 7 = 1 THEN 'NaN'::float8 WHEN i % 5 = 0 THEN -0.0::float8 WHEN i % 5 = 1 THEN 0.0::float8 ELSE (i % 12)::float8 END,
	CASE WHEN i % 8 = 0 THEN NULL ELSE 's' || lpad((i % 10)::text, 2, '0') END,
	i,
	CASE WHEN i % 7 = 0 THEN NULL WHEN i % 5 = 0 THEN 0 ELSE (i % 4) + 1 END,
	CASE WHEN i % 6 = 0 THEN NULL ELSE 'str_' || i END,
	CASE WHEN i % 8 = 0 THEN NULL ELSE ('00000000-0000-0000-0000-' || lpad(i::text, 12, '0'))::uuid END,
	CASE WHEN i % 9 = 0 THEN NULL ELSE (i % 2 = 0) END
FROM generate_series(1, 400) i;

CREATE INDEX wf_col ON wf_t USING sift_col (id, p_txt, p_icu, p_nd, p_bpchar, p_uuid, p_date, p_ts, p_tstz, p_num, p_f4, p_f8, p_bool, ord_f8, ord_txt, val, nval, sval, uval, bval);
CREATE INDEX wf_col_txt ON wf_t USING sift_col (p_txt, id, ord_txt, val, nval, sval) WITH (key_order = 'p_txt');
ANALYZE wf_t;
VACUUM FREEZE wf_t;

CREATE FUNCTION wf_check(q text, expect_sift bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	d int;
	c int;
	used bool := false;
	l text;
	q_pg text;
BEGIN
	PERFORM set_config('sift.agg_force', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift Window\)' THEN used := true; END IF;
	END LOOP;
	EXECUTE 'CREATE TEMP TABLE _wfa AS ' || q;
	PERFORM set_config('sift.enable_agg', 'off', true);
	q_pg := q;
	EXECUTE 'CREATE TEMP TABLE _wfb AS ' || q_pg;
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.agg_force', 'off', true);
	SELECT count(*) INTO c FROM _wfa;
	SELECT count(*) INTO d FROM ((TABLE _wfa EXCEPT ALL TABLE _wfb) UNION ALL (TABLE _wfb EXCEPT ALL TABLE _wfa)) t;
	DROP TABLE _wfa, _wfb;
	IF used <> expect_sift THEN
		RETURN format('PLAN_MISMATCH(used=%s expect=%s) rows=%s diff=%s', used, expect_sift, c, d);
	END IF;
	RETURN format('%s rows=%s diff=%s', CASE WHEN used THEN 'sift' ELSE 'pg' END, c, d);
END $$;

-- 1. Non-deterministic collation must safely refuse Sift Window and match PostgreSQL
SELECT wf_check('SELECT id, count(*) OVER (PARTITION BY p_nd) AS c FROM wf_t', false) AS non_det_coll;
SELECT wf_check('SELECT id, count(*) OVER (PARTITION BY p_bpchar) AS c FROM wf_t', false) AS non_det_bpchar;

-- 2. Non-integer PARTITION BY keys: -0.0 == +0.0, NaN grouped, Inf separate, numeric 0.0 == 0.00, exact peer tie handling in PERCENT_RANK / CUME_DIST
SELECT wf_check(
	'SELECT id, round(percent_rank() OVER w::numeric, 6) AS pr, round(cume_dist() OVER w::numeric, 6) AS cd, ntile(5) OVER w AS nt, last_value(sval) OVER w AS lv FROM wf_t WINDOW w AS (PARTITION BY p_f8, p_num ORDER BY ord_f8 NULLS FIRST, id)',
	true
) AS part_f8_num;

SELECT wf_check(
	'SELECT id, round(percent_rank() OVER w::numeric, 6) AS pr, round(cume_dist() OVER w::numeric, 6) AS cd, count(*) OVER w AS c FROM wf_t WINDOW w AS (PARTITION BY p_f4, p_bool ORDER BY ord_f8 NULLS LAST)',
	true
) AS part_f4_bool_ties;

SELECT wf_check(
	'SELECT id, nth_value(uval, 2) OVER w AS nv, lag(bval, 2, true) OVER w AS lg, lead(uval, 1) OVER w AS ld FROM wf_t WINDOW w AS (PARTITION BY p_uuid, p_tstz ORDER BY ord_txt, id ROWS BETWEEN 1 FOLLOWING AND 3 FOLLOWING EXCLUDE GROUP)',
	true
) AS part_uuid_tstz_excl_group;

SELECT wf_check(
	'SELECT id, sum(val) OVER w AS sv, first_value(sval) OVER w AS fv, last_value(sval) OVER w AS lv FROM wf_t WINDOW w AS (PARTITION BY p_icu ORDER BY ord_f8, id GROUPS BETWEEN 1 PRECEDING AND 1 FOLLOWING EXCLUDE CURRENT ROW)',
	true
) AS part_icu_groups_excl_cur;

SELECT wf_check(
	'SELECT id, sum(val) OVER w AS sv, last_value(sval) OVER w AS lv, nth_value(sval, 2) OVER w AS nv FROM wf_t WINDOW w AS (PARTITION BY p_date, p_ts ORDER BY ord_f8 NULLS FIRST, id ROWS BETWEEN 2 PRECEDING AND 1 FOLLOWING EXCLUDE TIES)',
	true
) AS part_date_ts_excl_ties;

-- 3. Partsort over text key_order index + FULL frame + empty sliding frame + NULL ntile / variable ntile & nth_value
SELECT wf_check(
	'SELECT id, first_value(sval) OVER w AS fv, last_value(sval) OVER w AS lv, nth_value(sval, 3) OVER w AS nv FROM wf_t WINDOW w AS (PARTITION BY p_txt ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING)',
	true
) AS partsort_full_frame;

SELECT wf_check(
	'SELECT id, count(*) OVER w AS c, sum(val) OVER w AS s, first_value(val) OVER w AS fv, last_value(val) OVER w AS lv, nth_value(val, 1) OVER w AS nv FROM wf_t WINDOW w AS (PARTITION BY p_txt ORDER BY id ROWS BETWEEN 3 PRECEDING AND 2 PRECEDING)',
	true
) AS empty_sliding_frame;

SELECT wf_check(
	'SELECT id, ntile(nval) OVER w AS nt, nth_value(sval, nval) OVER w AS nv FROM wf_t WHERE nval IS NULL OR nval >= 1 WINDOW w AS (PARTITION BY p_date, p_ts ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING)',
	true
) AS var_ntile_leading_nulls;

SELECT wf_check(
	'SELECT id, ntile(NULL::int) OVER w AS nt, nth_value(sval, NULL::int) OVER w AS nv FROM wf_t WINDOW w AS (PARTITION BY p_txt ORDER BY id)',
	true
) AS const_null_ntile_nth;

SELECT wf_check(
	'SELECT id, count(*) OVER (PARTITION BY p_txt ORDER BY id) FROM wf_t WHERE id < 0',
	true
) AS empty_input;

-- 4. Runtime spill in both Regroup and FrameBuf
BEGIN;
SET LOCAL work_mem = '128kB';
UPDATE pg_class SET reltuples = 5 WHERE relname IN ('wf_t', 'wf_col');
SELECT wf_check(
	'SELECT id, ntile(nval) OVER w AS nt, nth_value(sval, 3) OVER w AS nv, last_value(sval) OVER w AS lv FROM wf_t WHERE nval IS NULL OR nval >= 1 WINDOW w AS (PARTITION BY p_f8, p_num ORDER BY id ROWS BETWEEN 2 PRECEDING AND 2 FOLLOWING EXCLUDE CURRENT ROW)',
	true
) AS spill_regroup_and_frame;
ROLLBACK;

-- 4b. Spill transition on wide varlena (12000-byte text) with work_mem = '64kB' on both sift_col and sift_table
CREATE TABLE wf_wide_c (id int PRIMARY KEY, k int NOT NULL, big text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO wf_wide_c
SELECT i, (i - 1) / 8, repeat(chr(97 + (i % 26)), 11990) || lpad(i::text, 10, '0')
FROM generate_series(1, 24) i;
CREATE INDEX wf_wide_col ON wf_wide_c USING sift_col (k, id, big) WITH (key_order = 'k');
VACUUM ANALYZE wf_wide_c;

CREATE TABLE wf_wide_t (LIKE wf_wide_c) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO wf_wide_t SELECT * FROM wf_wide_c;
ANALYZE wf_wide_t;

BEGIN;
SET LOCAL work_mem = '64kB';
SELECT wf_check(
	'SELECT id, first_value(big) OVER w AS fv, last_value(big) OVER w AS lv FROM wf_wide_c WINDOW w AS (PARTITION BY k ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING)',
	true
) AS wide_spill_col_both;
SELECT wf_check(
	'SELECT id, last_value(big) OVER w AS lv FROM wf_wide_c WINDOW w AS (PARTITION BY k ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING)',
	true
) AS wide_spill_col_transition;
SELECT wf_check(
	'SELECT id, first_value(big) OVER w AS fv, last_value(big) OVER w AS lv FROM wf_wide_t WINDOW w AS (PARTITION BY k ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING)',
	true
) AS wide_spill_table_both;
SELECT wf_check(
	'SELECT id, last_value(big) OVER w AS lv FROM wf_wide_t WINDOW w AS (PARTITION BY k ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING)',
	true
) AS wide_spill_table_transition;
ROLLBACK;

DROP TABLE wf_wide_c, wf_wide_t;

-- 5. Exact PostgreSQL errors for ntile(<= 0) and nth_value(..., <= 0) including on empty frame
SET sift.agg_force = on;
\set ON_ERROR_STOP off
SELECT ntile(0) OVER (PARTITION BY p_txt ORDER BY id) FROM wf_t LIMIT 1;
SELECT ntile(-2) OVER (PARTITION BY p_date ORDER BY id) FROM wf_t LIMIT 1;
SELECT ntile(nval) OVER (PARTITION BY p_txt ORDER BY id) FROM wf_t WHERE p_txt = 'k0' LIMIT 1;
SELECT nth_value(val, 0) OVER (PARTITION BY p_txt ORDER BY id ROWS BETWEEN 3 PRECEDING AND 2 PRECEDING) FROM wf_t LIMIT 1;
SELECT nth_value(val, -1) OVER (PARTITION BY p_txt ORDER BY id) FROM wf_t LIMIT 1;
\set ON_ERROR_STOP on
RESET sift.agg_force;

-- 6. F2 sift_table with key_order = 'c_bp' (char(n)): raw padded byte order never matches bpcharcmp, even under C collation
CREATE TABLE wf_bp_nd (id int PRIMARY KEY, c_bp char(4) COLLATE win_nd_coll NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('wf_bp_nd', 'key_order', 'c_bp') IS NOT NULL AS nd_ko;
INSERT INTO wf_bp_nd SELECT i, CASE WHEN i <= 1000 THEN 'ABC' WHEN i <= 1010 THEN 'BBB' ELSE 'abc' END FROM generate_series(1, 2010) i;
ANALYZE wf_bp_nd;

CREATE TABLE wf_bp_icu (id int PRIMARY KEY, c_bp char(4) COLLATE "en-x-icu" NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('wf_bp_icu', 'key_order', 'c_bp') IS NOT NULL AS icu_ko;
INSERT INTO wf_bp_icu SELECT i, CASE WHEN i % 2 = 0 THEN 'a' ELSE 'B' END FROM generate_series(1, 2000) i;
ANALYZE wf_bp_icu;

CREATE TABLE wf_bp_c (id int PRIMARY KEY, c_bp char(4) COLLATE "C" NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('wf_bp_c', 'key_order', 'c_bp') IS NOT NULL AS c_ko;
INSERT INTO wf_bp_c SELECT i, CASE WHEN i % 2 = 0 THEN 'a' ELSE E'a\n' END FROM generate_series(1, 2000) i;
ANALYZE wf_bp_c;

CREATE FUNCTION wf_bp_check(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	c int;
	d int;
	fv text;
	fc bigint;
BEGIN
	CREATE TEMP TABLE _bpa (ord serial, c_bp bpchar, cnt bigint);
	CREATE TEMP TABLE _bpb (ord serial, c_bp bpchar, cnt bigint);
	EXECUTE 'INSERT INTO _bpa (c_bp, cnt) ' || q;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'INSERT INTO _bpb (c_bp, cnt) ' || q;
	PERFORM set_config('sift.enable_agg', 'on', true);
	SELECT count(*) INTO c FROM _bpa;
	SELECT count(*) INTO d FROM ((TABLE _bpa EXCEPT ALL TABLE _bpb) UNION ALL (TABLE _bpb EXCEPT ALL TABLE _bpa)) t;
	SELECT replace(rtrim(c_bp), E'\n', '\n'), cnt INTO fv, fc FROM _bpa ORDER BY ord LIMIT 1;
	DROP TABLE _bpa, _bpb;
	RETURN format('rows=%s diff=%s first=%s(%s)', c, d, fv, fc);
END $$;

SELECT wf_bp_check('SELECT c_bp, count(*) OVER (PARTITION BY c_bp) FROM wf_bp_nd ORDER BY c_bp, id') AS bpchar_nd_default_gucs;
SELECT wf_bp_check('SELECT c_bp, count(*) OVER (PARTITION BY c_bp) FROM wf_bp_icu ORDER BY c_bp, id') AS bpchar_icu_default_gucs;
SELECT wf_bp_check('SELECT c_bp, count(*) OVER (PARTITION BY c_bp) FROM wf_bp_c ORDER BY c_bp, id') AS bpchar_c_newline_default_gucs;
SELECT wf_bp_check('SELECT DISTINCT ON (c_bp) c_bp, id::bigint FROM wf_bp_icu ORDER BY c_bp, id') AS bpchar_icu_distinct_on;
SELECT wf_bp_check('SELECT DISTINCT ON (c_bp) c_bp, id::bigint FROM wf_bp_c ORDER BY c_bp, id') AS bpchar_c_distinct_on;

DROP FUNCTION wf_bp_check(text);
DROP TABLE wf_bp_nd, wf_bp_icu, wf_bp_c;
DROP FUNCTION wf_check(text, bool);
DROP TABLE wf_t;
DROP COLLATION win_nd_coll;
