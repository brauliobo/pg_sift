-- Pillar 7 regression gate (Format 2.0, parallel Gather + SEC_PREAGG + SIFT_PROJ_AGG):
-- Exact EXCEPT ALL parity vs PG SeqScan on BOTH Format 2.0 sift_col and sift_table over rows with:
--   - 3VL NULLs
--   - INT64_MAX (9223372036854775807) and INT64_MIN (-9223372036854775808)
--   - date / timestamptz 'infinity' and '-infinity'
--   - float8 'NaN', 'Infinity', '-Infinity', -0.0, +0.0
--   - America/New_York DST transitions (spring-forward / fall-back) + Etc/GMT+5 date_trunc
-- across GROUP BY, FILTER, NOT IN, IS DISTINCT FROM, Top-N NULLS FIRST/LAST LIMIT 15,
-- SEC_PREAGG (parallel Gather), and SIFT_PROJ_AGG (single-process projection per path.c:557-558).
\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET TimeZone = 'UTC';
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE TABLE facts_col (
	id int NOT NULL,
	entity_id int,
	dim_id int,
	big_val bigint,
	small_val int,
	metric_b int,
	f_val float8,
	ev_date date,
	ev_ts timestamptz
) WITH (autovacuum_enabled = false, parallel_workers = 2);

INSERT INTO facts_col
SELECT
	i,
	CASE WHEN i % 41 = 0 THEN NULL ELSE 1 + (i % 16) END,
	CASE WHEN i % 13 = 0 THEN NULL ELSE 1 + (i % 5) END,
	CASE
		WHEN i % 19 = 0 THEN NULL
		WHEN i % 197 = 1 THEN '9223372036854775807'::bigint
		WHEN i % 197 = 2 THEN '-9223372036854775808'::bigint
		ELSE ((i % 400) - 200)::bigint * 1000
	END,
	CASE WHEN i % 17 = 0 THEN NULL ELSE (i % 50) - 25 END,
	CASE WHEN i % 23 = 0 THEN NULL ELSE (i * 7) % 100 END,
	CASE
		WHEN i % 29 = 0 THEN NULL
		WHEN i % 199 = 1 THEN 'NaN'::float8
		WHEN i % 199 = 2 THEN 'Infinity'::float8
		WHEN i % 199 = 3 THEN '-Infinity'::float8
		WHEN i % 199 = 4 THEN '-0.0'::float8
		WHEN i % 199 = 5 THEN '0.0'::float8
		ELSE ((i % 200) - 100)::float8 / 4.0
	END,
	CASE
		WHEN i % 31 = 0 THEN NULL
		WHEN i % 211 = 1 THEN 'infinity'::date
		WHEN i % 211 = 2 THEN '-infinity'::date
		ELSE date '2024-01-01' + (i % 365)
	END,
	CASE
		WHEN i % 37 = 0 THEN NULL
		WHEN i % 223 = 1 THEN 'infinity'::timestamptz
		WHEN i % 223 = 2 THEN '-infinity'::timestamptz
		WHEN i % 7 = 0 THEN timestamptz '2024-03-10 05:30:00+00' + ((i % 8) * interval '30 minutes')
		WHEN i % 7 = 1 THEN timestamptz '2024-11-03 04:30:00+00' + ((i % 8) * interval '30 minutes')
		ELSE timestamptz '2024-06-15 00:00:00+00' + ((i % 96) * interval '45 minutes')
	END
FROM generate_series(1, 4096) i;

CREATE INDEX facts_col_idx ON facts_col USING sift_col (
	id, entity_id, dim_id, big_val, small_val, metric_b, f_val, ev_date, ev_ts
) WITH (key_order = 'entity_id, id', preagg = 'cube(entity_id: metric_b, big_val)');
VACUUM (FREEZE, ANALYZE) facts_col;
CREATE INDEX col_by_ent_dim ON facts_col USING sift_preagg (entity_id, dim_id)
	INCLUDE (small_val, big_val)
	WITH (measures = 'count(*), sum(small_val), min(big_val), max(big_val)', granularity = 'granule', base = 'facts_col_idx');
SELECT sift.merge('facts_col_idx', true) >= 0 AS col_merged;

CREATE TABLE facts_tbl (
	id int NOT NULL,
	entity_id int,
	dim_id int,
	big_val bigint,
	small_val int,
	metric_b int,
	f_val float8,
	ev_date date,
	ev_ts timestamptz
) USING sift_table WITH (autovacuum_enabled = false, parallel_workers = 2);
SELECT sift.table_set_option('facts_tbl', 'key_order', 'entity_id, id') IS NOT NULL AS tbl_ko_set;
SELECT sift.table_set_option('facts_tbl', 'preagg', 'cube(entity_id: metric_b, big_val)') IS NOT NULL AS option_set;
INSERT INTO facts_tbl SELECT * FROM facts_col;
SELECT sift.promote('facts_tbl') >= 0 AS tbl_promoted;
VACUUM (FREEZE, ANALYZE) facts_tbl;
CREATE INDEX tbl_by_ent_dim ON facts_tbl USING sift_preagg (entity_id, dim_id)
	INCLUDE (small_val, big_val)
	WITH (measures = 'count(*), sum(small_val), min(big_val), max(big_val)', granularity = 'granule');
SELECT sift.merge('facts_tbl', true) >= 0 AS tbl_merged;

CREATE FUNCTION pg_temp.par_check(
	q text,
	expect_gather bool,
	expect_preagg bool,
	expect_proj text,
	OUT plan_ok bool,
	OUT diff bigint
) LANGUAGE plpgsql AS $$
DECLARE
	p jsonb;
	has_sift bool;
	workers_ok bool;
	has_gather bool;
	preagg_ok bool;
	proj_ok bool;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.agg_force', 'on', true);
	PERFORM set_config('sift.test_agg_par_min_rows', '0', true);
	PERFORM set_config('max_parallel_workers_per_gather', '2', true);
	PERFORM set_config('parallel_setup_cost', '0', true);
	PERFORM set_config('parallel_tuple_cost', '0', true);
	PERFORM set_config('min_parallel_table_scan_size', '0', true);
	PERFORM set_config('min_parallel_index_scan_size', '0', true);

	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	has_sift := jsonb_path_exists(p, '$.**."Custom Plan Provider" ? (@ like_regex "^Sift ")');
	workers_ok := jsonb_path_exists(p, '$.**."Workers Launched" ? (@ >= 1)');
	has_gather := jsonb_path_exists(p, '$.**."Node Type" ? (@ == "Gather" || @ == "Gather Merge")');
	preagg_ok := (NOT expect_preagg) OR jsonb_path_exists(p, '$.**."Answered From Stored Aggregates" ? (@ > 0)');
	proj_ok := (expect_proj IS NULL) OR (
		(jsonb_path_query_first(p, '$.**."Derived Index"') #>> '{}') LIKE '%by_ent_dim'
		AND jsonb_path_exists(p, '$.**."Answered From Stored Aggregates" ? (@ > 0)')
		AND NOT has_gather
	);
	plan_ok := has_sift AND preagg_ok AND proj_ok AND (CASE WHEN expect_gather THEN workers_ok ELSE true END);

	EXECUTE 'CREATE TEMP TABLE _got ON COMMIT DROP AS ' || q;
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.enable_col_scan', 'off', true);
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	PERFORM set_config('enable_indexonlyscan', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _want ON COMMIT DROP AS ' || q;

	SELECT (SELECT count(*) FROM (SELECT * FROM _got EXCEPT ALL SELECT * FROM _want) a)
	     + (SELECT count(*) FROM (SELECT * FROM _want EXCEPT ALL SELECT * FROM _got) b)
	INTO diff;
	DROP TABLE _got, _want;
END $$;

CREATE TABLE pg_temp.cases (
	n serial,
	tag text,
	expect_gather bool,
	expect_preagg bool,
	expect_proj text,
	q text
);

INSERT INTO pg_temp.cases (tag, expect_gather, expect_preagg, expect_proj, q) VALUES
	('gb_null_int64_bounds', true, false, NULL,
	 $q$SELECT entity_id, dim_id, count(*) AS c, sum(big_val) AS sb, min(big_val) AS mnb, max(big_val) AS mxb,
	           min(ev_date) AS mnd, max(ev_date) AS mxd, min(ev_ts) AS mnt, max(ev_ts) AS mxt
	    FROM __REL__ GROUP BY entity_id, dim_id$q$),
	('gb_float8_specials', true, false, NULL,
	 $q$SELECT dim_id, count(*) AS c, count(f_val) AS cf, min(f_val) AS mnf, max(f_val) AS mxf
	    FROM __REL__ GROUP BY dim_id$q$),
	('gb_float8_filter_specials', true, false, NULL,
	 $q$SELECT entity_id, count(*) AS c, sum(small_val) AS s
	    FROM __REL__ WHERE f_val IS NULL OR f_val IN ('NaN'::float8, 'Infinity'::float8, '-Infinity'::float8, -0.0::float8)
	    GROUP BY entity_id$q$),
	('gb_float8_key_specials', false, false, NULL,
	 $q$SELECT f_val, count(*) AS c, sum(small_val) AS s
	    FROM __REL__ WHERE f_val IS NULL OR f_val IN ('NaN'::float8, 'Infinity'::float8, '-Infinity'::float8, 0.0::float8)
	    GROUP BY f_val$q$),
	('gb_date_inf_key', true, false, NULL,
	 $q$SELECT ev_date, count(*) AS c, min(big_val) AS mn
	    FROM __REL__ WHERE ev_date IS NULL OR ev_date IN ('infinity'::date, '-infinity'::date) OR ev_date < date '2024-01-15'
	    GROUP BY ev_date$q$),
	('gb_tz_ny_dst_hour', true, false, NULL,
	 $q$SELECT date_trunc('hour', ev_ts, 'America/New_York') AS hr, count(*) AS c, sum(small_val) AS s
	    FROM __REL__ GROUP BY 1$q$),
	('gb_tz_gmt5_day', true, false, NULL,
	 $q$SELECT date_trunc('day', ev_ts, 'Etc/GMT+5') AS dy, count(*) AS c, sum(metric_b) AS sm
	    FROM __REL__ GROUP BY 1$q$),
	('filter_3vl_and_bounds', true, false, NULL,
	 $q$SELECT entity_id,
	           count(*) FILTER (WHERE dim_id = 1) AS c_d1,
	           count(*) FILTER (WHERE dim_id IS NULL) AS c_null,
	           count(*) FILTER (WHERE f_val = 'NaN'::float8) AS c_nan,
	           count(*) FILTER (WHERE f_val = 'Infinity'::float8 OR f_val = '-Infinity'::float8) AS c_inf,
	           count(*) FILTER (WHERE big_val = 9223372036854775807 OR big_val = -9223372036854775808) AS c_i64,
	           count(*) FILTER (WHERE ev_date = 'infinity'::date OR ev_date = '-infinity'::date) AS c_dinf,
	           sum(small_val) FILTER (WHERE f_val >= 0.0) AS s_ge0
	    FROM __REL__ GROUP BY entity_id$q$),
	('not_in_3vl_clean', true, false, NULL,
	 $q$SELECT entity_id, count(*) AS c, sum(small_val) AS s, sum(metric_b) AS sm
	    FROM __REL__ WHERE dim_id NOT IN (1, 2) GROUP BY entity_id$q$),
	('not_in_3vl_with_null', true, false, NULL,
	 $q$SELECT entity_id, count(*) AS c
	    FROM __REL__ WHERE dim_id NOT IN (1, NULL) GROUP BY entity_id$q$),
	('is_distinct_from', true, false, NULL,
	 $q$SELECT entity_id, count(*) AS c, min(big_val) AS mnb, max(f_val) AS mxf
	    FROM __REL__
	    WHERE dim_id IS DISTINCT FROM 1
	      AND ev_date IS DISTINCT FROM 'infinity'::date
	      AND f_val IS DISTINCT FROM 'NaN'::float8
	    GROUP BY entity_id$q$),
	('is_distinct_from_null', true, false, NULL,
	 $q$SELECT dim_id, count(*) AS c, sum(metric_b) AS sm
	    FROM __REL__ WHERE dim_id IS DISTINCT FROM NULL GROUP BY dim_id$q$),
	('topn_big_nulls_first', true, false, NULL,
	 $q$SELECT id, big_val, f_val, ev_date
	    FROM __REL__ ORDER BY big_val ASC NULLS FIRST, id ASC LIMIT 15$q$),
	('topn_fval_nulls_last', true, false, NULL,
	 $q$SELECT id, f_val, ev_ts
	    FROM __REL__ ORDER BY f_val DESC NULLS LAST, id ASC LIMIT 15$q$),
	('topn_ts_nulls_first', true, false, NULL,
	 $q$SELECT id, ev_ts, ev_date
	    FROM __REL__ ORDER BY ev_ts DESC NULLS FIRST, id ASC LIMIT 15$q$),
	('sec_preagg_parallel', true, true, NULL,
	 $q$SELECT entity_id, count(*) AS c, sum(metric_b) AS sm, min(big_val) AS mnb, max(big_val) AS mxb
	    FROM __REL__ GROUP BY entity_id$q$),
	('proj_agg_single_proc', false, false, 'by_ent_dim',
	 $q$SELECT entity_id, dim_id, count(*) AS c, sum(small_val) AS ss, min(big_val) AS mnb, max(big_val) AS mxb
	    FROM __REL__ GROUP BY entity_id, dim_id$q$),
	('not_in_3vl_proj', false, false, 'by_ent_dim',
	 $q$SELECT entity_id, count(*) AS c, sum(small_val) AS s
	    FROM __REL__ WHERE dim_id NOT IN (1, 2) GROUP BY entity_id$q$);

SELECT c.n, c.tag,
       col.plan_ok AS col_plan_ok, col.diff = 0 AS col_same,
       tbl.plan_ok AS tbl_plan_ok, tbl.diff = 0 AS tbl_same
FROM pg_temp.cases c
CROSS JOIN LATERAL pg_temp.par_check(replace(c.q, '__REL__', 'facts_col'), c.expect_gather, c.expect_preagg, c.expect_proj) col
CROSS JOIN LATERAL pg_temp.par_check(replace(c.q, '__REL__', 'facts_tbl'), c.expect_gather, c.expect_preagg, c.expect_proj) tbl
ORDER BY c.n;

SELECT count(*) = 0 AS col_check_clean FROM sift.check('facts_col_idx', true);
SELECT count(*) = 0 AS tbl_check_clean FROM sift.check('facts_tbl', true);

DROP TABLE facts_col, facts_tbl;
RESET sift.test_limits;
RESET max_parallel_maintenance_workers;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET jit;
RESET TimeZone;
RESET client_min_messages;
DROP EXTENSION pg_sift_test, pg_sift;
