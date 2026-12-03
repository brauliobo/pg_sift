-- Extended vexpr coverage: TEXT ops (LOWER, UPPER, SUBSTR, CONCAT/||, COALESCE, CASE),
-- JSONB ->>, INT2/FLOAT4 arithmetic, unconstrained NUMERIC add/sub/mul, non-UTC date_trunc,
-- ILIKE, and regex (~*), on BOTH sift_col and sift_table (serial + parallel).
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET TIME ZONE 'UTC';

CREATE TABLE facts (
	id int NOT NULL,
	entity_id int NOT NULL,
	small_v int2,
	real_v float4,
	num_v numeric,
	dim_code text,
	payload jsonb,
	event_ts timestamptz,
	metric_i int
) WITH (autovacuum_enabled = false, parallel_workers = 2);

INSERT INTO facts
SELECT
	i,
	i % 25,
	CASE WHEN i % 17 = 0 THEN NULL ELSE ((i % 200) - 100)::int2 END,
	CASE WHEN i % 19 = 0 THEN NULL ELSE ((i % 100) - 50)::float4 / 4.0::float4 END,
	CASE
		WHEN i % 23 = 0 THEN NULL
		WHEN i = 5 THEN 'NaN'::numeric
		WHEN i = 7 THEN 'Infinity'::numeric
		ELSE ((i % 500) - 250)::numeric / 8.0 + 0.000125
	END,
	CASE
		WHEN i % 13 = 0 THEN NULL
		WHEN i % 11 = 0 THEN 'Café_' || i
		ELSE (ARRAY['Alpha', 'BeTa', 'gamma_123', 'DELTA'])[1 + (i % 4)] || '_' || (i % 10)
	END,
	CASE
		WHEN i % 29 = 0 THEN NULL
		WHEN i % 7 = 0 THEN jsonb_build_object('tier', 'gold')
		ELSE jsonb_build_object('region', (ARRAY['East', 'West', 'North', 'South'])[1 + (i % 4)], 'rank', i % 5)
	END,
	CASE
		WHEN i % 31 = 0 THEN NULL
		WHEN i % 5 = 0 THEN timestamptz '2024-03-10 06:30:00+00' + ((i % 6) * interval '30 minutes')
		WHEN i % 5 = 1 THEN timestamptz '2024-11-03 05:30:00+00' + ((i % 6) * interval '30 minutes')
		ELSE timestamptz '2024-06-15 00:00:00+00' + (i * interval '37 minutes')
	END,
	CASE WHEN i % 15 = 0 THEN NULL ELSE (i * 13) % 100 END
FROM generate_series(1, 3000) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, small_v, real_v, num_v, dim_code, payload, event_ts, metric_i);
VACUUM (FREEZE, ANALYZE) facts;

BEGIN;
SET LOCAL sift.test_create_format1 = off;
SET LOCAL sift.test_limits = 'f2_granule_rows=512';
CREATE TABLE facts_par (LIKE facts) WITH (autovacuum_enabled = false, parallel_workers = 2);
INSERT INTO facts_par SELECT * FROM facts;
CREATE INDEX facts_par_col ON facts_par USING sift_col (id, entity_id, small_v, real_v, num_v, dim_code, payload, event_ts, metric_i);
CREATE TABLE facts_tbl (LIKE facts) USING sift_table WITH (autovacuum_enabled = false, parallel_workers = 2);
INSERT INTO facts_tbl SELECT * FROM facts;
COMMIT;
VACUUM (FREEZE, ANALYZE) facts_par, facts_tbl;

CREATE FUNCTION vx_check(tag text, q text, OUT pushed bool, OUT same bool) LANGUAGE plpgsql AS $$
DECLARE
	line text;
	plan text := '';
	got text;
	want text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		plan := plan || line || E'\n';
	END LOOP;
	pushed := plan ~ 'Custom Scan \(Sift (Top-N|Ordered Scan)\)' AND plan !~ E'\n[[:space:]]+Filter:';
	EXECUTE 'SELECT md5(coalesce(string_agg(x::text, E''\n'' ORDER BY x::text), '''')) FROM (' || q || ') x' INTO got;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'SELECT md5(coalesce(string_agg(x::text, E''\n'' ORDER BY x::text), '''')) FROM (' || q || ') x' INTO want;
	same := got IS NOT DISTINCT FROM want;
END $$;

-- Top-N compiles WHERE quals strictly with sift_agg_vexpr_quals (if vexpr rejects an op, Sift Top-N cannot be chosen!)
CREATE TABLE cases (n serial, tag text, q text);
INSERT INTO cases (tag, q) VALUES
	('text_lower',    $q$SELECT id FROM __REL__ WHERE lower(dim_code) = 'alpha_1' ORDER BY id LIMIT 20$q$),
	('text_upper',    $q$SELECT id FROM __REL__ WHERE upper(dim_code) = 'BETA_2' ORDER BY id LIMIT 20$q$),
	('text_substr3',  $q$SELECT id FROM __REL__ WHERE substr(dim_code, 1, 5) = 'Alpha' ORDER BY id LIMIT 20$q$),
	('text_substr2',  $q$SELECT id FROM __REL__ WHERE substr(dim_code, 7) = '123_3' ORDER BY id LIMIT 20$q$),
	('text_substr_u8',$q$SELECT id FROM __REL__ WHERE substr(dim_code, 1, 4) = 'Café' ORDER BY id LIMIT 20$q$),
	('text_concat_op',$q$SELECT id FROM __REL__ WHERE dim_code || '!' = 'DELTA_0!' ORDER BY id LIMIT 20$q$),
	('text_concat_fn',$q$SELECT id FROM __REL__ WHERE concat(dim_code, '-', 'x') = 'Alpha_1-x' OR concat(dim_code, 'z') = 'z' ORDER BY id LIMIT 20$q$),
	('text_coalesce', $q$SELECT id FROM __REL__ WHERE coalesce(dim_code, 'none') = 'none' ORDER BY id LIMIT 20$q$),
	('text_case',     $q$SELECT id FROM __REL__ WHERE CASE WHEN metric_i > 50 THEN lower(dim_code) ELSE upper(dim_code) END = 'alpha_1' ORDER BY id LIMIT 20$q$),
	('jsonb_text',    $q$SELECT id FROM __REL__ WHERE payload ->> 'region' = 'East' ORDER BY id LIMIT 20$q$),
	('jsonb_lower',   $q$SELECT id FROM __REL__ WHERE lower(payload ->> 'region') = 'west' ORDER BY id LIMIT 20$q$),
	('int2_arith',    $q$SELECT id FROM __REL__ WHERE small_v + 5::int2 > 50::int2 AND abs(small_v) * 2::int2 < 180::int2 ORDER BY id LIMIT 20$q$),
	('int2_div_mod',  $q$SELECT id FROM __REL__ WHERE small_v <> 0::int2 AND (small_v / 3::int2) + (small_v % 3::int2) > 10::int2 ORDER BY id LIMIT 20$q$),
	('float4_arith',  $q$SELECT id FROM __REL__ WHERE (real_v + 1.5::float4) * 2.0::float4 - 0.5::float4 > 10.0::float4 ORDER BY id LIMIT 20$q$),
	('float4_div',    $q$SELECT id FROM __REL__ WHERE real_v <> 0.0::float4 AND (real_v / 2.0::float4) < -5.0::float4 ORDER BY id LIMIT 20$q$),
	('num_add_sub',   $q$SELECT id FROM __REL__ WHERE num_v + 1.25 - 0.5 > 10.0 ORDER BY id LIMIT 20$q$),
	('num_mul',       $q$SELECT id FROM __REL__ WHERE num_v * 3.125 > 40.0 ORDER BY id LIMIT 20$q$),
	('tz_ny_day',     $q$SELECT id FROM __REL__ WHERE date_trunc('day', event_ts, 'America/New_York') = timestamptz '2024-03-10 05:00:00+00' ORDER BY id LIMIT 20$q$),
	('tz_ny_hour',    $q$SELECT id FROM __REL__ WHERE date_trunc('hour', event_ts, 'America/New_York') >= timestamptz '2024-11-03 05:00:00+00' AND date_trunc('hour', event_ts, 'America/New_York') <= timestamptz '2024-11-03 09:00:00+00' ORDER BY id LIMIT 20$q$),
	('tz_gmt5_day',   $q$SELECT id FROM __REL__ WHERE date_trunc('day', event_ts, 'Etc/GMT+5') >= timestamptz '2024-06-20 05:00:00+00' ORDER BY id LIMIT 20$q$);

SELECT c.n, c.tag,
       col.pushed AS col_pushed, col.same AS col_same,
       tbl.pushed AS tbl_pushed, tbl.same AS tbl_same
FROM cases c
CROSS JOIN LATERAL vx_check(c.tag, replace(c.q, '__REL__', 'facts')) col
CROSS JOIN LATERAL vx_check(c.tag, replace(c.q, '__REL__', 'facts_tbl')) tbl
ORDER BY c.n;

-- Parallel pass over representative vexpr subset on BOTH sift_col and sift_table
CREATE FUNCTION vx_par_check(
	tag text,
	q text,
	OUT workers_ok bool,
	OUT sift_plan bool,
	OUT no_filter bool,
	OUT nonempty bool,
	OUT same bool
) LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
	got text;
	want text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.agg_force', 'on', true);
	PERFORM set_config('sift.test_agg_par_min_rows', '0', true);
	PERFORM set_config('max_parallel_workers_per_gather', '2', true);
	PERFORM set_config('parallel_setup_cost', '0', true);
	PERFORM set_config('parallel_tuple_cost', '0', true);
	PERFORM set_config('min_parallel_table_scan_size', '0', true);
	PERFORM set_config('min_parallel_index_scan_size', '0', true);
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO plan;
	workers_ok := jsonb_path_exists(plan, '$.**."Workers Launched" ? (@ >= 1)');
	sift_plan := jsonb_path_exists(plan, '$.**."Custom Plan Provider" ? (@ like_regex "^Sift ")');
	no_filter := NOT jsonb_path_exists(plan, '$.** ? (exists(@."Filter"))');
	EXECUTE 'SELECT md5(coalesce(string_agg(x::text, E''\n'' ORDER BY x::text), '''')) FROM (' || q || ') x' INTO got;
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	EXECUTE 'SELECT md5(coalesce(string_agg(x::text, E''\n'' ORDER BY x::text), '''')) FROM (' || q || ') x' INTO want;
	nonempty := got <> md5('');
	same := got IS NOT DISTINCT FROM want;
END $$;

CREATE TABLE par_cases (n serial, tag text, q text);
INSERT INTO par_cases (tag, q) VALUES
	('par_u8_lower_substr', $q$SELECT id FROM __REL__ WHERE lower(dim_code) = 'alpha_1' OR substr(dim_code, 1, 4) = 'Café' ORDER BY id LIMIT 20$q$),
	('par_jsonb_text',      $q$SELECT id FROM __REL__ WHERE payload ->> 'region' = 'East' ORDER BY id LIMIT 20$q$),
	('par_numeric_unconst', $q$SELECT id FROM __REL__ WHERE num_v + 1.25 > 10.0 ORDER BY id LIMIT 20$q$),
	('par_tz_ny_day',       $q$SELECT id FROM __REL__ WHERE date_trunc('day', event_ts, 'America/New_York') = timestamptz '2024-03-10 05:00:00+00' ORDER BY id LIMIT 20$q$),
	('par_ilike',           $q$SELECT id FROM __REL__ WHERE dim_code ILIKE 'beta_%' ORDER BY id LIMIT 20$q$),
	('par_regex_ci',        $q$SELECT id FROM __REL__ WHERE dim_code ~* '^(alpha|delta)_[0-2]$' ORDER BY id LIMIT 20$q$),
	('par_agg_ilike_regex', $q$SELECT entity_id, count(*), sum(metric_i) FROM __REL__ WHERE dim_code ILIKE 'beta_%' OR dim_code ~* '^café_' GROUP BY entity_id$q$),
	('par_agg_jsonb_num',   $q$SELECT entity_id, count(*) FROM __REL__ WHERE payload ->> 'region' = 'East' AND num_v + 1.25 > 10.0 GROUP BY entity_id$q$);

SELECT c.n, c.tag, p.*
FROM par_cases c
CROSS JOIN LATERAL vx_par_check(c.tag, replace(c.q, '__REL__', 'facts_par')) p
ORDER BY c.n;

SELECT c.n, c.tag, p.*
FROM par_cases c
CROSS JOIN LATERAL vx_par_check(c.tag, replace(c.q, '__REL__', 'facts_tbl')) p
ORDER BY c.n;

-- Error parity: int2 overflow and negative substr length
CREATE TABLE edge_facts (id int, s int2, f float4, t text) WITH (autovacuum_enabled = false);
INSERT INTO edge_facts VALUES (1, 32767, 1e38::float4, 'hello');
CREATE INDEX edge_facts_col ON edge_facts USING sift_col (id, s, f, t);
VACUUM (FREEZE, ANALYZE) edge_facts;

DO $$
BEGIN
	PERFORM id FROM edge_facts WHERE s + 1::int2 > 0::int2 ORDER BY id LIMIT 1;
	RAISE NOTICE 'int2_ovf: no error';
EXCEPTION WHEN numeric_value_out_of_range THEN
	RAISE NOTICE 'int2_ovf: %', SQLERRM;
END $$;

DO $$
BEGIN
	PERFORM id FROM edge_facts WHERE f * 10.0::float4 > 0.0::float4 ORDER BY id LIMIT 1;
	RAISE NOTICE 'float4_ovf: no error';
EXCEPTION WHEN numeric_value_out_of_range THEN
	RAISE NOTICE 'float4_ovf: %', SQLERRM;
END $$;

DO $$
BEGIN
	PERFORM id FROM edge_facts WHERE substr(t, 1, -1) = '' ORDER BY id LIMIT 1;
	RAISE NOTICE 'substr_neg: no error';
EXCEPTION WHEN substring_error THEN
	RAISE NOTICE 'substr_neg: %', SQLERRM;
END $$;

DROP FUNCTION vx_check(text, text), vx_par_check(text, text);
DROP TABLE par_cases, cases, facts, facts_par, facts_tbl, edge_facts;
