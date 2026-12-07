-- Wave H4: float4/float8/numeric/date=timestamp lookup keys, IS NOT DISTINCT FROM, bound_of() dimension expressions, and text/uuid SIP (deterministic vs non-deterministic collation).
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET extra_float_digits = 0;

CREATE COLLATION h4_nd_icu (provider = icu, locale = 'und-u-ks-level2', deterministic = false);

CREATE TABLE h4_f (
	id int PRIMARY KEY,
	g int NOT NULL,
	f4 real,
	f8 float8,
	n1 numeric(10, 2),
	n2 numeric,
	d date,
	ts timestamp,
	tz timestamptz,
	t text,
	vc varchar(40),
	t_icu text COLLATE "und-x-icu",
	t_nd text COLLATE h4_nd_icu,
	u uuid,
	k1 int,
	k2 int
) WITH (autovacuum_enabled = false);

INSERT INTO h4_f VALUES
	(1, 0, '-0.0'::float4, 'NaN'::float8, 1.00, 1.000, '2024-01-10', '2024-01-10 00:00:00', '2024-01-10 00:00:00+00', 'alpha', 'alpha', 'Ab', 'Ab', '11111111-1111-1111-1111-111111111111', 1, NULL),
	(2, 1, '+0.0'::float4, '-0.0'::float8, 1.0, 'NaN', '2024-01-11', '2024-01-10 12:00:00', '2024-01-10 12:00:00+00', 'beta', 'beta', 'ab', 'ab', '22222222-2222-2222-2222-222222222222', NULL, 2),
	(3, 2, 'NaN'::float4, '+0.0'::float8, NULL, 'Infinity', 'infinity', 'infinity', 'infinity', NULL, NULL, 'cd', 'cd', NULL, NULL, NULL),
	(4, 0, '-NaN'::float4, '1.5'::float8, 2.50, '-Infinity', '500000-01-01', '2024-01-11 00:00:00', '2024-01-11 00:00:00+00', 'gamma_long_key_value', 'gamma_long_key_value', NULL, NULL, '33333333-3333-3333-3333-333333333333', 2, 2);

INSERT INTO h4_f
SELECT i, i % 5, (i % 7)::float4, (i % 9)::float8,
	   (i % 10)::numeric(10, 2) + 0.50, (i % 10)::numeric + 0.500,
	   date '2024-01-01' + (i % 20), timestamp '2024-01-01' + ((i % 20) || ' days')::interval + ((i % 2) * interval '12 hours'),
	   timestamptz '2024-01-01 00:00:00+00' + ((i % 20) || ' days')::interval,
	   'k' || (i % 30), 'k' || (i % 30), 'k' || (i % 30), 'k' || (i % 30),
	   md5((i % 30)::text)::uuid,
	   CASE WHEN i % 13 = 0 THEN NULL ELSE i % 6 END,
	   CASE WHEN i % 11 = 0 THEN NULL ELSE i % 4 END
FROM generate_series(10, 2500) i;

CREATE TABLE h4_ft (LIKE h4_f INCLUDING DEFAULTS) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO h4_ft SELECT * FROM h4_f;

CREATE INDEX h4_f_col ON h4_f USING sift_col (id, g, f4, f8, n1, n2, d, ts, tz, t, vc, t_icu, t_nd, u, k1, k2);

CREATE TABLE h4_d (
	id int PRIMARY KEY,
	f4 real,
	f8 float8,
	n1 numeric(10, 2),
	n2 numeric,
	d date,
	ts timestamp,
	t text,
	vc varchar(40),
	t_icu text COLLATE "und-x-icu",
	t_nd text COLLATE h4_nd_icu,
	u uuid,
	k1 int,
	k2 int,
	z int,
	val int
) WITH (autovacuum_enabled = false);

INSERT INTO h4_d VALUES
	(1, '+0.0'::float4, 'NaN'::float8, 1.0, 1.0, '2024-01-10', '2024-01-10 00:00:00', 'alpha', 'alpha', 'ab', 'ab', '11111111-1111-1111-1111-111111111111', 1, NULL, 1, 100),
	(2, 'NaN'::float4, '+0.0'::float8, 1.00, 'NaN', '2024-01-10', '2024-01-10 12:00:00', 'beta', 'beta', 'Ab', 'ef', '22222222-2222-2222-2222-222222222222', NULL, 2, 2, 200),
	(3, '-0.0'::float4, '2.5'::float8, NULL, 'Infinity', 'infinity', 'infinity', NULL, NULL, NULL, NULL, NULL, NULL, NULL, 0, 300),
	(4, '1.5'::float4, '-0.0'::float8, 2.500, '-Infinity', '2024-01-11', '2024-01-11 00:00:00', 'gamma_long_key_value', 'gamma_long_key_value', 'cd', 'cd', '33333333-3333-3333-3333-333333333333', 2, 2, 3, 400),
	(5, '99.0'::float4, '99.0'::float8, 99.00, 99, '2024-03-01', '2024-03-01 00:00:00', 'unmatched', 'unmatched', 'unmatched', 'unmatched', '44444444-4444-4444-4444-444444444444', 99, 99, 4, 500);

CREATE TABLE h4_u_nnd (k int, val int, CONSTRAINT h4_u_nnd_uk UNIQUE NULLS NOT DISTINCT (k));
INSERT INTO h4_u_nnd VALUES (1, 10), (2, 20), (NULL, 30);

CREATE TABLE h4_u_nulls (k int, val int, CONSTRAINT h4_u_nulls_uk UNIQUE (k));
INSERT INTO h4_u_nulls VALUES (1, 10), (NULL, 30), (NULL, 40);

VACUUM (FREEZE, ANALYZE) h4_f, h4_ft, h4_d, h4_u_nnd, h4_u_nulls;

CREATE FUNCTION h4_parity(q text) RETURNS TABLE(rows_on bigint, diff bigint)
LANGUAGE plpgsql AS $$
DECLARE d bigint; c bigint;
BEGIN
	PERFORM set_config('sift.agg_force', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE format('CREATE TEMP TABLE h4_on ON COMMIT DROP AS %s', q);
	SELECT count(*) INTO c FROM h4_on;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('CREATE TEMP TABLE h4_off ON COMMIT DROP AS %s', q);
	SELECT count(*) INTO d FROM ((TABLE h4_on EXCEPT ALL TABLE h4_off) UNION ALL (TABLE h4_off EXCEPT ALL TABLE h4_on)) x;
	DROP TABLE h4_on, h4_off;
	rows_on := c; diff := d;
	RETURN NEXT;
END $$;

CREATE FUNCTION h4_has_plan(q text, pat text, verb bool DEFAULT false) RETURNS bool
LANGUAGE plpgsql AS $$
DECLARE
	stmt text;
	line text;
BEGIN
	stmt := 'EXPLAIN (' || CASE WHEN verb THEN 'VERBOSE, ' ELSE '' END || 'COSTS OFF) ' || q;
	PERFORM set_config('sift.agg_force', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR line IN EXECUTE stmt LOOP
		IF line ~ pat THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;

SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexscan = off;

-- 1. float4 / float8 / numeric / date = timestamp lookup keys (index & sift_table)
SELECT label, (h4_parity(q)).*, h4_has_plan(q, 'Sift Aggregate') AS agg_plan FROM (VALUES
	('f4=f4', 'SELECT f.f4, d.id, count(*), sum(d.val) FROM h4_f f JOIN h4_d d ON f.f4 = d.f4 GROUP BY 1, 2'),
	('f8=f8', 'SELECT f.f8, d.id, count(*), sum(d.val) FROM h4_f f JOIN h4_d d ON f.f8 = d.f8 GROUP BY 1, 2'),
	('f4=f8', 'SELECT f.f4, d.id, count(*), sum(d.val) FROM h4_f f JOIN h4_d d ON f.f4 = d.f8 GROUP BY 1, 2'),
	('n1=n1', 'SELECT f.n1, d.id, count(*), sum(d.val) FROM h4_f f JOIN h4_d d ON f.n1 = d.n1 GROUP BY 1, 2'),
	('n2=n2', 'SELECT f.n2, d.id, count(*), sum(d.val) FROM h4_f f JOIN h4_d d ON f.n2 = d.n2 GROUP BY 1, 2'),
	('d=ts', 'SELECT f.d, d.id, count(*), sum(d.val) FROM h4_f f JOIN h4_d d ON f.d = d.ts GROUP BY 1, 2'),
	('ts=d', 'SELECT f.ts, d.id, count(*), sum(d.val) FROM h4_f f JOIN h4_d d ON f.ts = d.d GROUP BY 1, 2'),
	('tz=d_fallback', 'SELECT f.g, count(*), sum(d.val) FROM h4_f f JOIN h4_d d ON f.tz = d.d GROUP BY 1'),
	('tbl_f8_n2_d_ts', 'SELECT f.n2, d.id, count(*) FROM h4_ft f LEFT JOIN h4_d d ON f.d = d.ts AND f.n2 = d.n2 GROUP BY 1, 2')
) t(label, q) ORDER BY label;

-- 2. IS NOT DISTINCT FROM (INNER, LEFT, RIGHT, FULL, SEMI, ANTI, composite, unique vs nullable)
SELECT label, (h4_parity(q)).*, h4_has_plan(q, 'Sift Aggregate') AS agg_plan FROM (VALUES
	('indf_inner', 'SELECT f.k1, d.id, count(*) FROM h4_f f JOIN h4_d d ON f.k1 IS NOT DISTINCT FROM d.k1 GROUP BY 1, 2'),
	('indf_left', 'SELECT f.k1, d.id, count(*) FROM h4_f f LEFT JOIN h4_d d ON f.k1 IS NOT DISTINCT FROM d.k1 GROUP BY 1, 2'),
	('indf_right', 'SELECT f.k1, d.id, count(f.id) AS cf, count(*) AS ct FROM h4_f f RIGHT JOIN h4_d d ON f.k1 IS NOT DISTINCT FROM d.k1 GROUP BY 1, 2'),
	('indf_full', 'SELECT f.k1, d.id, count(*) FROM h4_f f FULL JOIN h4_d d ON f.k1 = d.k1 AND f.k2 IS NOT DISTINCT FROM d.k2 GROUP BY 1, 2'),
	('indf_semi', 'SELECT f.k1, count(*) FROM h4_f f WHERE EXISTS (SELECT 1 FROM h4_d d WHERE f.k1 IS NOT DISTINCT FROM d.k1) GROUP BY 1'),
	('indf_anti', 'SELECT f.k1, count(*) FROM h4_f f WHERE NOT EXISTS (SELECT 1 FROM h4_d d WHERE f.k1 IS NOT DISTINCT FROM d.k1) GROUP BY 1'),
	('indf_comp_eq_and', 'SELECT f.k1, f.k2, d.id, count(*) FROM h4_f f LEFT JOIN h4_d d ON f.k1 = d.k1 AND f.k2 IS NOT DISTINCT FROM d.k2 GROUP BY 1, 2, 3'),
	('indf_n2', 'SELECT f.n2, d.id, count(*) FROM h4_f f LEFT JOIN h4_d d ON f.n2 IS NOT DISTINCT FROM d.n2 GROUP BY 1, 2'),
	('indf_d_ts', 'SELECT f.d, d.id, count(*) FROM h4_f f LEFT JOIN h4_d d ON f.d IS NOT DISTINCT FROM d.ts GROUP BY 1, 2'),
	('indf_nnd_topn', 'SELECT f.id, u.val FROM h4_f f JOIN h4_u_nnd u ON f.k1 IS NOT DISTINCT FROM u.k ORDER BY f.id LIMIT 10'),
	('indf_nulls_topn', 'SELECT f.id, u.val FROM h4_f f JOIN h4_u_nulls u ON f.k1 IS NOT DISTINCT FROM u.k ORDER BY f.id, u.val NULLS LAST LIMIT 15')
) t(label, q) ORDER BY label;

-- 3. bound_of() dimension expressions + safety guards
SELECT label, (h4_parity(q)).*, h4_has_plan(q, 'daterange\(|tsrange\(|int4range\(', true) AS range_plan FROM (VALUES
	('date_plus', 'SELECT d.id, count(*), sum(f.g) FROM h4_f f JOIN h4_d d ON f.d BETWEEN d.d AND d.d + 30 WHERE d.id <= 4 GROUP BY 1'),
	('date_plus_left_commuted', 'SELECT d.id, count(d.val) AS cd, count(*) AS ct FROM h4_f f LEFT JOIN h4_d d ON d.d + 30 >= f.d AND d.d <= f.d AND d.id <= 4 GROUP BY 1'),
	('ts_plus_interval', 'SELECT d.id, count(*), sum(f.g) FROM h4_f f JOIN h4_d d ON f.ts BETWEEN d.ts AND d.ts + interval ''7 days'' WHERE d.id <= 4 GROUP BY 1'),
	('date_bounded_plus', 'SELECT d.id, count(*), sum(f.g) FROM h4_f f JOIN h4_d d ON f.d BETWEEN d.d AND d.d + 30 WHERE d.d BETWEEN ''2024-01-01'' AND ''2024-06-01'' GROUP BY 1'),
	('date_coalesce', 'SELECT d.id, count(*), sum(f.g) FROM h4_f f JOIN h4_d d ON f.d BETWEEN COALESCE(d.d, ''2024-01-01''::date) AND LEAST(COALESCE(d.d, ''2024-01-01''::date), ''2024-03-01''::date) WHERE d.id <= 4 GROUP BY 1'),
	('ts_coalesce', 'SELECT d.id, count(*), sum(f.g) FROM h4_f f JOIN h4_d d ON f.ts BETWEEN COALESCE(d.ts, ''2024-01-01''::timestamp) AND GREATEST(d.ts, ''2024-01-15''::timestamp) WHERE d.id <= 4 GROUP BY 1'),
	('int_bounded_plus', 'SELECT d.id, count(*) FROM h4_f f JOIN h4_d d ON f.id BETWEEN d.id AND d.id + 30 WHERE d.id BETWEEN 1 AND 4 GROUP BY 1'),
	('expr_raising_guard', 'SELECT d.id, count(*) FROM h4_f f JOIN h4_d d ON f.id BETWEEN 1 AND 100 / d.z WHERE d.z > 0 GROUP BY 1'),
	('expr_volatile_guard', 'SELECT d.id, count(*) FROM h4_f f JOIN h4_d d ON f.id BETWEEN d.id AND d.id + (random() * 0)::int GROUP BY 1'),
	('expr_multirel_guard', 'SELECT d.id, count(*) FROM h4_f f JOIN h4_d d ON f.d >= d.d AND f.d <= d.d + f.g AND d.id <= 4 GROUP BY 1')
) t(label, q) ORDER BY label;

-- 4. SIP on text, varchar, uuid, deterministic ICU vs non-deterministic ICU (20k rows)
CREATE TABLE h4_sip_f (
	id int PRIMARY KEY,
	t text,
	vc varchar(40),
	t_icu text COLLATE "und-x-icu",
	t_nd text COLLATE h4_nd_icu,
	u uuid
) WITH (autovacuum_enabled = false);
INSERT INTO h4_sip_f
SELECT i,
	   CASE WHEN i % 97 = 0 THEN NULL WHEN i = 1 THEN repeat('wide_sip_key_', 100) ELSE 'k' || (i % 500) END,
	   CASE WHEN i % 97 = 0 THEN NULL ELSE 'v' || (i % 500) END,
	   CASE WHEN i % 500 = 0 THEN 'Ab' ELSE 'i' || (i % 500) END,
	   CASE WHEN i % 500 = 0 THEN 'Ab' ELSE 'n' || (i % 500) END,
	   CASE WHEN i % 97 = 0 THEN NULL ELSE md5((i % 500)::text)::uuid END
FROM generate_series(1, 20000) i;
CREATE INDEX h4_sip_f_col ON h4_sip_f USING sift_col (id, t, vc, t_icu, t_nd, u);
CREATE TABLE h4_sip_ft (LIKE h4_sip_f INCLUDING DEFAULTS) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO h4_sip_ft SELECT * FROM h4_sip_f;

CREATE TABLE h4_sip_d (
	id int PRIMARY KEY,
	t text,
	vc varchar(40),
	t_icu text COLLATE "und-x-icu",
	t_nd text COLLATE h4_nd_icu,
	u uuid,
	keep bool NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO h4_sip_d
SELECT i,
	   CASE WHEN i = 1 THEN repeat('wide_sip_key_', 100) WHEN i = 2 THEN NULL ELSE 'k' || i END,
	   CASE WHEN i = 2 THEN NULL ELSE 'v' || i END,
	   CASE WHEN i = 3 THEN 'ab' WHEN i = 4 THEN 'Ab' ELSE 'i' || i END,
	   CASE WHEN i = 3 THEN 'ab' ELSE 'n' || i END,
	   CASE WHEN i = 2 THEN NULL ELSE md5(i::text)::uuid END,
	   i <= 10
FROM generate_series(1, 500) i;
VACUUM (FREEZE, ANALYZE) h4_sip_f, h4_sip_ft, h4_sip_d;

SELECT label, (h4_parity(q)).*, h4_has_plan(q, 'Sift Join Filter') AS sip_plan FROM (VALUES
	('sip_col_text', 'SELECT f.id AS fid, d.id AS did FROM h4_sip_f f JOIN h4_sip_d d ON f.t = d.t WHERE d.keep'),
	('sip_col_varchar', 'SELECT f.id AS fid, d.id AS did FROM h4_sip_f f JOIN h4_sip_d d ON f.vc = d.vc WHERE d.keep'),
	('sip_col_uuid', 'SELECT f.id AS fid, d.id AS did FROM h4_sip_f f JOIN h4_sip_d d ON f.u = d.u WHERE d.keep'),
	('sip_col_det_icu', 'SELECT f.id AS fid, d.id AS did FROM h4_sip_f f JOIN h4_sip_d d ON f.t_icu = d.t_icu WHERE d.keep'),
	('sip_col_nondet_icu_refused', 'SELECT f.id AS fid, d.id AS did FROM h4_sip_f f JOIN h4_sip_d d ON f.t_nd = d.t_nd WHERE d.keep'),
	('sip_tbl_text', 'SELECT f.id AS fid, d.id AS did FROM h4_sip_ft f JOIN h4_sip_d d ON f.t = d.t WHERE d.keep'),
	('sip_tbl_uuid', 'SELECT f.id AS fid, d.id AS did FROM h4_sip_ft f JOIN h4_sip_d d ON f.u = d.u WHERE d.keep')
) t(label, q) ORDER BY label;

-- Spill and parallel parity checks
SET work_mem = '64kB';
SELECT 'spill_indf_left' AS label, (h4_parity('SELECT f.k1, d.id, count(*) FROM h4_f f LEFT JOIN h4_d d ON f.k1 IS NOT DISTINCT FROM d.k1 GROUP BY 1, 2')).*;
RESET work_mem;

SET max_parallel_workers = 4;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SELECT 'par_sip_text' AS label, (h4_parity('SELECT f.id AS fid, d.id AS did FROM h4_sip_f f JOIN h4_sip_d d ON f.t = d.t WHERE d.keep')).*;
SELECT 'par_sip_uuid' AS label, (h4_parity('SELECT f.id AS fid, d.id AS did FROM h4_sip_f f JOIN h4_sip_d d ON f.u = d.u WHERE d.keep')).*;
SELECT 'par_sip_tbl_text' AS label, (h4_parity('SELECT f.id AS fid, d.id AS did FROM h4_sip_ft f JOIN h4_sip_d d ON f.t = d.t WHERE d.keep')).*;
SELECT 'par_sip_tbl_uuid' AS label, (h4_parity('SELECT f.id AS fid, d.id AS did FROM h4_sip_ft f JOIN h4_sip_d d ON f.u = d.u WHERE d.keep')).*;
SELECT 'par_indf_left' AS label, (h4_parity('SELECT f.k1, d.id, count(*) FROM h4_f f LEFT JOIN h4_d d ON f.k1 IS NOT DISTINCT FROM d.k1 GROUP BY 1, 2')).*;
RESET max_parallel_workers;
RESET max_parallel_workers_per_gather;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;
RESET min_parallel_index_scan_size;

-- 5. Wave H4 bound_dim() 22008 overflow parity + positive raise + non-finite sift_table GROUP BY
CREATE TABLE h4_dim_ovf (id int PRIMARY KEY, d date, ts timestamp) WITH (autovacuum_enabled = false);
INSERT INTO h4_dim_ovf VALUES (1, '2024-01-10', '2024-01-10 00:00:00'), (2, '5874897-12-31', '294276-12-31 00:00:00');
VACUUM (FREEZE, ANALYZE) h4_dim_ovf;

CREATE FUNCTION h4_outcome(q text, agg_on bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.agg_force', 'on', true);
	PERFORM set_config('sift.enable_agg', agg_on::text, true);
	EXECUTE format('SELECT coalesce(string_agg(x::text, '','' ORDER BY x::text), ''<empty>'') FROM (%s) x', q) INTO r;
	RETURN 'OK:' || r;
EXCEPTION WHEN OTHERS THEN
	RETURN 'ERR:' || SQLSTATE;
END $$;

SELECT tbl || ':' || label AS case_name,
       h4_outcome(format(q, tbl), true) = h4_outcome(format(q, tbl), false) AS same,
       h4_outcome(format(q, tbl), true) AS outcome
FROM unnest(ARRAY['h4_f', 'h4_ft']) tbl, (VALUES
	('ovf_left_date_pli', 'SELECT d.id, count(*) FROM %s f LEFT JOIN h4_dim_ovf d ON f.d >= d.d AND f.d <= d.d + 30 WHERE f.d < date ''2025-01-01'' GROUP BY 1'),
	('ovf_empty_date_pli', 'SELECT d.id, count(*) FROM %s f JOIN h4_dim_ovf d ON f.d >= d.d AND f.d <= d.d + 30 WHERE f.g = -999 GROUP BY 1'),
	('ovf_empty_ts_pl_iv', 'SELECT d.id, count(*) FROM %s f JOIN h4_dim_ovf d ON f.ts >= d.ts AND f.ts <= d.ts + interval ''7 days'' WHERE f.g = -999 GROUP BY 1'),
	('ovf_empty_date_ts', 'SELECT d.id, count(*) FROM %s f JOIN h4_dim_ovf d ON f.ts >= d.ts AND f.ts <= d.d::timestamp WHERE f.g = -999 GROUP BY 1'),
	('ovf_hit_raises_22008', 'SELECT d.id, count(*) FROM %s f LEFT JOIN h4_dim_ovf d ON f.d >= d.d AND f.d <= d.d + 30 GROUP BY 1'),
	('ovf_trunc_swapped_cmp_22008', 'SELECT d.id, count(*) FROM %s f JOIN h4_dim_ovf d ON f.g = d.id AND date_trunc(''month'', d.d) >= ''2020-01-01''::timestamptz WHERE d.d >= ''2020-01-01'' AND ''2019-01-01''::date <= d.d GROUP BY 1')
) v(label, q) ORDER BY 1;

-- Non-finite floats in sift_table after VACUUM FREEZE (covers F1 exceptions + F2)
SELECT label, (h4_parity(q)).* FROM (VALUES
	('tbl_groupby_f4_nan', 'SELECT f4, count(*) FROM h4_ft GROUP BY 1'),
	('tbl_groupby_f8_nan', 'SELECT f8, count(*) FROM h4_ft GROUP BY 1')
) t(label, q) ORDER BY label;

-- 6. Mergejoinable raising equalities in root->eq_classes must disable SIP in either key order
SET enable_indexonlyscan = off;
CREATE TABLE h4_sip_raise_f (
	id int PRIMARY KEY,
	dim_id int NOT NULL,
	doc jsonb NOT NULL,
	z int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO h4_sip_raise_f
SELECT i,
	   1 + (i % 500),
	   CASE WHEN i = 19999 THEN '{"k": "bad"}'::jsonb ELSE jsonb_build_object('k', (i % 10)::text) END,
	   CASE WHEN i = 19998 THEN 0 ELSE 1 + (i % 5) END
FROM generate_series(1, 20000) i;
CREATE INDEX h4_sip_raise_f_col ON h4_sip_raise_f USING sift_col (id, dim_id, doc, z);
CREATE TABLE h4_sip_raise_ft (LIKE h4_sip_raise_f INCLUDING DEFAULTS) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO h4_sip_raise_ft SELECT * FROM h4_sip_raise_f;
CREATE TABLE h4_sip_raise_d (
	id int PRIMARY KEY,
	k int NOT NULL,
	keep bool NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO h4_sip_raise_d SELECT i, i % 10, i <= 10 FROM generate_series(1, 500) i;
VACUUM (FREEZE, ANALYZE) h4_sip_raise_f, h4_sip_raise_ft, h4_sip_raise_d;

SELECT tbl || ':' || label AS case_name,
       h4_has_plan(format(q, tbl), 'Sift Join Filter') AS sip_plan,
       h4_outcome(format(q, tbl), true) = h4_outcome(format(q, tbl), false) AS same,
       h4_outcome(format(q, tbl), true) AS outcome
FROM unnest(ARRAY['h4_sip_raise_f', 'h4_sip_raise_ft']) tbl, (VALUES
	('eq_cast_first', 'SELECT f.id FROM %s f JOIN h4_sip_raise_d d ON f.dim_id = d.id AND (f.doc->>''k'')::int = d.k WHERE d.keep'),
	('eq_cast_second', 'SELECT f.id FROM %s f JOIN h4_sip_raise_d d ON (f.doc->>''k'')::int = d.k AND f.dim_id = d.id WHERE d.keep'),
	('eq_div_first', 'SELECT f.id FROM %s f JOIN h4_sip_raise_d d ON f.dim_id = d.id AND 100 / f.z = d.k WHERE d.keep'),
	('eq_div_second', 'SELECT f.id FROM %s f JOIN h4_sip_raise_d d ON 100 / f.z = d.k AND f.dim_id = d.id WHERE d.keep')
) v(label, q) ORDER BY 1;

-- Overflowing numeric Aggref in piped star join (sift_agg_gen_raises) beside raising join ON
SELECT tbl || ':' || label AS case_name,
       h4_outcome(format(q, tbl), true) = h4_outcome(format(q, tbl), false) AS same,
       h4_outcome(format(q, tbl), true) AS outcome
FROM unnest(ARRAY['h4_f', 'h4_ft']) tbl, (VALUES
	('gen_sum_n2_inf_vs_div', 'SELECT d.id, sum(f.n2) FROM %s f LEFT JOIN h4_dim_ovf d ON f.g = d.id AND 1 / (d.id - 1) > 0 GROUP BY 1')
) v(label, q) ORDER BY 1;

-- virtual_top must not resolve virtual Var(1, attno) against rtable[0] (RIGHT JOIN generate_series)
CREATE TABLE h4_vtop_f (
	id int PRIMARY KEY,
	g int NOT NULL,
	big int4 NOT NULL,
	z int4 NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO h4_vtop_f SELECT i, 1 + (i % 2), CASE WHEN i = 500 THEN 2147483647 ELSE i END, CASE WHEN i = 500 THEN 0 ELSE 1 + (i % 5) END FROM generate_series(1, 500) i;
CREATE INDEX h4_vtop_f_col ON h4_vtop_f USING sift_col (id, g, big, z);
CREATE TABLE h4_vtop_ft (LIKE h4_vtop_f INCLUDING DEFAULTS) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO h4_vtop_ft SELECT * FROM h4_vtop_f;
VACUUM (FREEZE, ANALYZE) h4_vtop_f, h4_vtop_ft;

SELECT tbl || ':' || label AS case_name,
       h4_outcome(format(q, tbl), true) = h4_outcome(format(q, tbl), false) AS same,
       h4_outcome(format(q, tbl), true) AS outcome
FROM unnest(ARRAY['h4_vtop_f', 'h4_vtop_ft']) tbl, (VALUES
	('virtual_top_right_gs_int4_ovf', 'SELECT f.g, sum(f.big + 1) FROM generate_series(1, 2) gs(k) RIGHT JOIN %s f ON gs.k = f.g WHERE 1 / f.z > 0 GROUP BY f.g')
) v(label, q) ORDER BY 1;
DROP TABLE h4_vtop_f, h4_vtop_ft;

-- planned_rtable_raises must inspect setOperations arms where PG leaves subroot->all_baserels NULL
CREATE TABLE h4_setop_d (id int PRIMARY KEY, k int NOT NULL, txt text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO h4_setop_d VALUES (1, 1, 'bad');
ANALYZE h4_setop_d;

SELECT tbl || ':' || label AS case_name,
       h4_outcome(format(q, tbl), true) = h4_outcome(format(q, tbl), false) AS same,
       h4_outcome(format(q, tbl), true) AS outcome
FROM unnest(ARRAY['h4_f', 'h4_ft']) tbl, (VALUES
	('setop_union_dim_empty_outer', 'SELECT d.k, count(*) FROM %s f JOIN (SELECT id, k FROM h4_setop_d UNION SELECT id, txt::int FROM h4_setop_d) d ON f.g = d.k WHERE f.id = -999 GROUP BY d.k'),
	('setop_intersect_dim_empty_outer', 'SELECT d.k, count(*) FROM %s f JOIN (SELECT id, k FROM h4_setop_d INTERSECT SELECT id, txt::int FROM h4_setop_d) d ON f.g = d.k WHERE f.id = -999 GROUP BY d.k'),
	('setop_except_dim_empty_outer', 'SELECT d.k, count(*) FROM %s f JOIN (SELECT id, k FROM h4_setop_d EXCEPT SELECT id, txt::int FROM h4_setop_d) d ON f.g = d.k WHERE f.id = -999 GROUP BY d.k')
) v(label, q) ORDER BY 1;
DROP TABLE h4_setop_d;

-- 7. Sound DateStyle-independent CoerceViaIO(DATEOID, CaseExpr(TEXTOID)) in shared AS MATERIALIZED CTE
CREATE TABLE h4_iso_f (id int PRIMARY KEY, g int NOT NULL, event_date date NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO h4_iso_f SELECT i, 1 + i % 3, date '2024-06-01' + (i % 150) FROM generate_series(1, 500) i;
CREATE INDEX h4_iso_f_col ON h4_iso_f USING sift_col (id, g, event_date);
CREATE TABLE h4_iso_ft (LIKE h4_iso_f INCLUDING DEFAULTS) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO h4_iso_ft SELECT * FROM h4_iso_f;
VACUUM (FREEZE, ANALYZE) h4_iso_f, h4_iso_ft;

CREATE FUNCTION h4_iso_pos(ds text, tbl text)
RETURNS TABLE (datestyle text, src text, rows_on bigint, diff bigint, agg_plan bool, cte_scan bool) LANGUAGE plpgsql AS $$
DECLARE q text;
BEGIN
	EXECUTE 'SET LOCAL DateStyle = ' || quote_literal(ds);
	q := format($q$
		WITH periods(k, shift) AS (VALUES ('cur', interval '0 days'), ('prev', interval '7 days')),
		c AS MATERIALIZED (
			SELECT e.g,
			       CAST((CAST((CASE WHEN e.event_date >= '2024-06-20' AND e.event_date <= '2024-09-21'
			                        THEN '2024-06-20' ELSE NULL END) AS date) + p.shift) AS date) AS d
			FROM %s e CROSS JOIN periods p
		)
		SELECT 1 AS arm, g, d, count(*) FROM c WHERE g = 1 GROUP BY g, d
		UNION ALL
		SELECT 2 AS arm, g, d, count(*) FROM c WHERE g = 2 GROUP BY g, d
	$q$, tbl);
	RETURN QUERY SELECT ds, tbl, p.rows_on, p.diff, h4_has_plan(q, 'Sift Aggregate'), h4_has_plan(q, 'CTE Scan')
	FROM h4_parity(q) p;
END $$;

SELECT (h4_iso_pos(ds, tbl)).*
FROM unnest(ARRAY['ISO, MDY', 'SQL, DMY', 'Postgres, DMY', 'German, YMD']) ds,
     unnest(ARRAY['h4_iso_f', 'h4_iso_ft']) tbl
ORDER BY 1, 2;

SELECT tbl || ':' || label AS case_name,
       h4_has_plan(format(q, tbl), 'CTE Scan') AS stays_materialized,
       h4_outcome(format(q, tbl), true) = h4_outcome(format(q, tbl), false) AS same,
       h4_outcome(format(q, tbl), true) AS outcome
FROM unnest(ARRAY['h4_iso_f', 'h4_iso_ft']) tbl, (VALUES
	('bad_text_22007',
	 $q$WITH periods(k, shift) AS (VALUES ('cur', interval '0 days')),
	    c AS MATERIALIZED (
	      SELECT e.g, CAST((CAST((CASE WHEN e.event_date >= '2024-06-20' AND e.event_date <= '2024-09-21' THEN 'not-a-date' ELSE NULL END) AS date) + p.shift) AS date) AS d
	      FROM %s e CROSS JOIN periods p
	    )
	    SELECT 1 AS arm, g, count(*) FROM c WHERE g = -999 GROUP BY g
	    UNION ALL SELECT 2, g, count(d) FROM c WHERE g = -999 GROUP BY g$q$),
	('feb_30_22008',
	 $q$WITH periods(k, shift) AS (VALUES ('cur', interval '0 days')),
	    c AS MATERIALIZED (
	      SELECT e.g, CAST((CAST((CASE WHEN e.event_date >= '2024-06-20' AND e.event_date <= '2024-09-21' THEN '2024-02-30' ELSE NULL END) AS date) + p.shift) AS date) AS d
	      FROM %s e CROSS JOIN periods p
	    )
	    SELECT 1 AS arm, g, count(*) FROM c WHERE g = -999 GROUP BY g
	    UNION ALL SELECT 2, g, count(d) FROM c WHERE g = -999 GROUP BY g$q$),
	('nonleap_feb29_22008',
	 $q$WITH periods(k, shift) AS (VALUES ('cur', interval '0 days')),
	    c AS MATERIALIZED (
	      SELECT e.g, CAST((CAST((CASE WHEN e.event_date >= '2024-06-20' AND e.event_date <= '2024-09-21' THEN '2023-02-29' ELSE NULL END) AS date) + p.shift) AS date) AS d
	      FROM %s e CROSS JOIN periods p
	    )
	    SELECT 1 AS arm, g, count(*) FROM c WHERE g = -999 GROUP BY g
	    UNION ALL SELECT 2, g, count(d) FROM c WHERE g = -999 GROUP BY g$q$),
	('year_zero_22008',
	 $q$WITH periods(k, shift) AS (VALUES ('cur', interval '0 days')),
	    c AS MATERIALIZED (
	      SELECT e.g, CAST((CAST((CASE WHEN e.event_date >= '2024-06-20' AND e.event_date <= '2024-09-21' THEN '0000-01-01' ELSE NULL END) AS date) + p.shift) AS date) AS d
	      FROM %s e CROSS JOIN periods p
	    )
	    SELECT 1 AS arm, g, count(*) FROM c WHERE g = -999 GROUP BY g
	    UNION ALL SELECT 2, g, count(d) FROM c WHERE g = -999 GROUP BY g$q$),
	('raising_when_22012',
	 $q$WITH periods(k, shift) AS (VALUES ('cur', interval '0 days')),
	    c AS MATERIALIZED (
	      SELECT e.g, CAST((CASE WHEN 1 / (e.id - 1) > 0 THEN '2024-06-20' END::date + p.shift) AS date) AS d
	      FROM %s e CROSS JOIN periods p
	    )
	    SELECT 1 AS arm, g, count(*) FROM c WHERE g = -999 GROUP BY g
	    UNION ALL SELECT 2, g, count(d) FROM c WHERE g = -999 GROUP BY g$q$)
) v(label, q) ORDER BY 1;

DROP FUNCTION h4_iso_pos(text, text);
DROP TABLE h4_iso_f, h4_iso_ft;

RESET enable_indexonlyscan;
RESET enable_indexscan;
RESET enable_bitmapscan;
RESET enable_seqscan;

DROP FUNCTION h4_parity(text), h4_has_plan(text, text, bool), h4_outcome(text, bool);
DROP TABLE h4_sip_raise_f, h4_sip_raise_ft, h4_sip_raise_d, h4_sip_f, h4_sip_ft, h4_sip_d, h4_u_nnd, h4_u_nulls, h4_f, h4_ft, h4_d, h4_dim_ovf;
DROP COLLATION h4_nd_icu;
