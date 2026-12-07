-- Track 10G-A: O(1) Sift Scope Summary time-series unlocks
--   P1: Shifted SCOPE_GRAIN_DAY (+ interval '1 year' / '1 month' / '-1 year') with contiguous leap-day & month-end collision merge
--   P2: SCOPE_GRAIN_WEEK (ISO Monday-start week coarsening over SEC_SCOPE_DAYBLOCKS, bare and shifted)
--   P3: Multi-arm CASE WHEN date-range periods (+ optional + p.iv, pure VALUES RTE_CTE double reference)
--   N1/N2/N3: Adversarial leap-day parity, COUNT(DISTINCT entity_id) & overflow fallback, non-UTC DST timezone fallback, overlapping CASE WHEN arms, raising shift guard, live L0/DV/pair-edit overlay
\set ON_ERROR_STOP on
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE t_gm_10g (
	group_id int NOT NULL,
	entity_id int NOT NULL,
	deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX t_gm_10g_active ON t_gm_10g (entity_id, group_id) WHERE deleted_at IS NULL;
CREATE INDEX t_gm_10g_journal ON t_gm_10g USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;
INSERT INTO t_gm_10g VALUES (10, 1, NULL), (10, 2, NULL), (10, 3, NULL), (20, 3, NULL), (20, 4, NULL);

CREATE TABLE t_facts_10g (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamp,
	val float8,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

-- Include leap year 2024 (Feb 28 & Feb 29) and 2025 (Jan 28..31 -> Feb 28 under + 1 month)
INSERT INTO t_facts_10g
SELECT
	g,
	1 + ((g - 1) % 4),
	DATE '2024-01-01' + ((g - 1) % 731),
	CASE WHEN g % 120 = 0 THEN TIMESTAMP '2025-06-01 00:00:00' ELSE NULL END,
	(5.0 + (g % 6))::float8,
	jsonb_build_object('overall', (5.0 + (g % 6))::float8)
FROM generate_series(1, 12000) g;

-- Secondary timestamptz table for DST fallback verification (N2) and UTC week/shifted-day summary checks
CREATE TABLE t_ts_10g (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_ts timestamptz NOT NULL,
	deleted_at timestamptz,
	val float8
) WITH (autovacuum_enabled = false);

INSERT INTO t_ts_10g
SELECT
	g,
	1 + ((g - 1) % 4),
	TIMESTAMPTZ '2024-01-01 00:00:00Z' + ((g - 1) % 731) * interval '1 day' + ((g % 24) || ' hours')::interval,
	NULL,
	(4.0 + (g % 7))::float8
FROM generate_series(1, 6000) g;

VACUUM (FREEZE, ANALYZE) t_gm_10g, t_facts_10g, t_ts_10g;

CREATE INDEX t_facts_10g_sift ON t_facts_10g USING sift_col
	(id, entity_id, event_date, deleted_at, val, doc)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8',
	buckets = 'doc.*: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> t_gm_10g(entity_id, group_id) using t_gm_10g_active max_multiplicity(3)'
);

CREATE INDEX t_ts_10g_sift ON t_ts_10g USING sift_col
	(id, entity_id, event_ts, deleted_at, val)
WITH (
	key_order = 'entity_id, event_ts',
	buckets = 'val: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> t_gm_10g(entity_id, group_id) using t_gm_10g_active max_multiplicity(3)'
);

CREATE FUNCTION pg_temp.check_10g(
	label text,
	idx regclass,
	q text,
	want_summary boolean DEFAULT true,
	tz text DEFAULT 'UTC'
) RETURNS TABLE(test_case text, ok boolean, got_summary boolean) LANGUAGE plpgsql AS $$
DECLARE
	f2 boolean;
	p text;
	plan text := '';
	sift_rows jsonb;
	pg_rows jsonb;
	is_sum boolean;
BEGIN
	PERFORM set_config('TimeZone', tz, true);
	SELECT format_major = 2 INTO f2 FROM sift.status(idx::text) LIMIT 1;
	SET LOCAL sift.enable_agg = on;
	FOR p IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		plan := plan || p || E'\n';
	END LOOP;
	is_sum := plan LIKE '%Custom Scan (Sift Scope Summary)%Scope Source: Stored summary%'
		AND plan NOT LIKE '%Member scan%';
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (' || q || ') t' INTO sift_rows;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (' || q || ') t' INTO pg_rows;
	SET LOCAL sift.enable_agg = on;
	PERFORM set_config('TimeZone', 'UTC', true);
	IF sift_rows IS DISTINCT FROM pg_rows THEN
		RAISE EXCEPTION '% parity mismatch (tz=%): sift=% pg=%', label, tz, sift_rows, pg_rows;
	END IF;
	IF f2 AND want_summary AND NOT is_sum THEN
		RAISE EXCEPTION '% expected Stored summary (tz=%), got plan=%', label, tz, plan;
	END IF;
	IF f2 AND NOT want_summary AND is_sum THEN
		RAISE EXCEPTION '% expected fallback (tz=%), got Stored summary plan=%', label, tz, plan;
	END IF;
	RETURN QUERY SELECT label, true, CASE WHEN f2 THEN is_sum ELSE want_summary END;
END $$;

-- P1: Shifted SCOPE_GRAIN_DAY (+ interval '1 year', + '1 month', - '1 year', by_key)
SELECT * FROM pg_temp.check_10g('P1_shifted_day_1y', 't_facts_10g_sift', $$
	SELECT (date_trunc('day', f.event_date)::date + interval '1 year')::date AS d,
	       count(*) AS n, sum(f.val) AS s, round(avg(f.val)::numeric, 6) AS a,
	       min(f.val) AS lo, max(f.val) AS hi,
	       count(f.id) FILTER (WHERE (f.doc->>'overall')::float8 >= 8.0) AS bins_hi,
	       count(DISTINCT f.id) AS dist_pk
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2024-01-01' AND f.event_date <= '2024-12-31'
	GROUP BY 1
	ORDER BY 1
$$, true);

SELECT * FROM pg_temp.check_10g('P1_shifted_day_1m_monthend', 't_facts_10g_sift', $$
	SELECT (date_trunc('day', f.event_date)::date + interval '1 month')::date AS d,
	       count(*) AS n, round(avg(f.val)::numeric, 6) AS a,
	       count(*) FILTER (WHERE (f.doc->>'overall')::float8 < 6.0) AS bins_lo
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-25' AND f.event_date <= '2025-02-05'
	GROUP BY 1
	ORDER BY 1
$$, true);

SELECT * FROM pg_temp.check_10g('P1_shifted_day_minus_1y_by_key', 't_facts_10g_sift', $$
	SELECT gm.group_id,
	       (date_trunc('day', f.event_date)::date - interval '1 year')::date AS d,
	       count(*) AS n, sum(f.val) AS s
	FROM t_facts_10g f
	JOIN t_gm_10g gm ON gm.entity_id = f.entity_id AND gm.deleted_at IS NULL
	WHERE f.deleted_at IS NULL
	  AND gm.group_id IN (10, 20)
	  AND f.event_date >= '2024-02-25' AND f.event_date <= '2024-03-03'
	GROUP BY 1, 2
	ORDER BY 1, 2
$$, true);

-- N1a: Verify exact merged 2025-02-28 row (2024-02-28 + 2024-02-29) directly
SELECT (date_trunc('day', f.event_date)::date + interval '1 year')::date AS d,
       count(*) AS n, sum(f.val) AS s, round(avg(f.val)::numeric, 6) AS a,
       count(f.id) FILTER (WHERE (f.doc->>'overall')::float8 >= 8.0) AS bins_hi
FROM t_facts_10g f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
  AND f.event_date >= '2024-02-27' AND f.event_date <= '2024-03-01'
GROUP BY 1
ORDER BY 1;

-- P2: SCOPE_GRAIN_WEEK (bare, + 0 day, shifted + 1 year, timestamptz in UTC, year boundary)
SELECT * FROM pg_temp.check_10g('P2_week_bare', 't_facts_10g_sift', $$
	SELECT date_trunc('week', f.event_date)::date AS w,
	       count(*) AS n, round(avg(f.val)::numeric, 6) AS a,
	       min(f.val) AS lo, max(f.val) AS hi,
	       count(f.id) FILTER (WHERE (f.doc->>'overall')::float8 >= 8.0) AS bins_hi,
	       count(DISTINCT f.id) AS dist_pk
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2024-12-23' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1
$$, true);

SELECT * FROM pg_temp.check_10g('P2_week_zero_shift', 't_facts_10g_sift', $$
	SELECT (date_trunc('week', f.event_date)::date + interval '0 day')::date AS w,
	       count(*) AS n, round(avg(f.val)::numeric, 6) AS a,
	       count(f.id) FILTER (WHERE (f.doc->>'overall')::float8 >= 8.0) AS bins_hi
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1
$$, true);

SELECT * FROM pg_temp.check_10g('P2_week_shifted_1y', 't_facts_10g_sift', $$
	SELECT (date_trunc('week', f.event_date)::date + interval '1 year')::date AS w,
	       count(*) AS n, round(avg(f.val)::numeric, 6) AS a
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2024-01-01' AND f.event_date <= '2024-12-31'
	GROUP BY 1
	ORDER BY 1
$$, true);

SELECT * FROM pg_temp.check_10g('P2_week_tstz_utc', 't_ts_10g_sift', $$
	SELECT date_trunc('week', f.event_ts) AS w,
	       count(*) AS n, round(avg(f.val)::numeric, 6) AS a
	FROM t_ts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_ts >= '2025-01-01 00:00:00Z' AND f.event_ts < '2025-04-01 00:00:00Z'
	GROUP BY 1
	ORDER BY 1
$$, true);

-- P3: Multi-arm CASE WHEN date-range periods (VALUES + RTE_CTE double reference + open/closed + ELSE)
SELECT * FROM pg_temp.check_10g('P3_case_periods_values', 't_facts_10g_sift', $$
	WITH periods AS (
		SELECT * FROM (VALUES
			('cur',  daterange('2025-01-01', '2025-12-31', '[]'), interval '0 day'),
			('prev', daterange('2024-01-01', '2024-12-31', '[]'), interval '1 year')
		) p(period, rng, iv)
	)
	SELECT p.period,
	       ((CASE
	          WHEN f.event_date >= '2024-01-01' AND f.event_date <= '2024-03-19' THEN DATE '2024-01-01'
	          WHEN f.event_date >= '2024-03-20' AND f.event_date <= '2024-06-20' THEN DATE '2024-03-20'
	          WHEN f.event_date >= '2024-06-21' AND f.event_date <= '2024-09-21' THEN DATE '2024-06-21'
	          WHEN f.event_date >= '2024-09-22' AND f.event_date <= '2024-12-31' THEN DATE '2024-09-22'
	          WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-19' THEN DATE '2025-01-01'
	          WHEN f.event_date >= '2025-03-20' AND f.event_date <= '2025-06-20' THEN DATE '2025-03-20'
	          WHEN f.event_date >= '2025-06-21' AND f.event_date <= '2025-09-21' THEN DATE '2025-06-21'
	          WHEN f.event_date >= '2025-09-22' AND f.event_date <= '2025-12-31' THEN DATE '2025-09-22'
	          ELSE NULL
	        END) + p.iv)::date AS bdate,
	       count(*) AS n, round(avg(f.val)::numeric, 6) AS a,
	       count(f.id) FILTER (WHERE (f.doc->>'overall')::float8 >= 8.0) AS bins_hi
	FROM t_facts_10g f
	JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND ((f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31')
	    OR (f.event_date >= '2024-01-01' AND f.event_date <= '2024-12-31'))
	GROUP BY 1, 2
	ORDER BY 1, 2
$$, true);

SELECT * FROM pg_temp.check_10g('P3_case_periods_rte_cte', 't_facts_10g_sift', $$
	WITH periods AS (
		VALUES
			('cur',  daterange('2025-01-01', '2025-12-31', '[]'), interval '0 day'),
			('prev', daterange('2024-01-01', '2024-12-31', '[]'), interval '1 year')
	),
	agg AS (
		SELECT p.column1 AS period,
		       ((CASE
		          WHEN f.event_date >= '2024-01-01' AND f.event_date <= '2024-03-19' THEN DATE '2024-01-01'
		          WHEN f.event_date >= '2024-03-20' AND f.event_date <= '2024-06-20' THEN DATE '2024-03-20'
		          WHEN f.event_date >= '2024-06-21' AND f.event_date <= '2024-09-21' THEN DATE '2024-06-21'
		          WHEN f.event_date >= '2024-09-22' AND f.event_date <= '2024-12-31' THEN DATE '2024-09-22'
		          WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-19' THEN DATE '2025-01-01'
		          WHEN f.event_date >= '2025-03-20' AND f.event_date <= '2025-06-20' THEN DATE '2025-03-20'
		          WHEN f.event_date >= '2025-06-21' AND f.event_date <= '2025-09-21' THEN DATE '2025-06-21'
		          WHEN f.event_date >= '2025-09-22' AND f.event_date <= '2025-12-31' THEN DATE '2025-09-22'
		          ELSE NULL
		        END) + p.column3)::date AS bdate,
		       count(*) AS n, round(avg(f.val)::numeric, 6) AS a
		FROM t_facts_10g f
		JOIN periods p ON f.event_date <@ p.column2
		WHERE f.deleted_at IS NULL
		  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY 1, 2
	)
	SELECT a.period, a.bdate, a.n, a.a
	FROM agg a
	JOIN periods p2 ON p2.column1 = a.period
	ORDER BY 1, 2
$$, true);

SELECT * FROM pg_temp.check_10g('P3_case_open_bounds_else', 't_facts_10g_sift', $$
	WITH periods(period, rng) AS (
		VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))
	)
	SELECT p.period,
	       CASE
	         WHEN f.event_date >= '2025-01-01' AND f.event_date < '2025-04-01' THEN 'q1'
	         WHEN f.event_date > '2025-03-31' AND f.event_date <= '2025-06-30' THEN 'q2'
	         ELSE 'h2'
	       END AS sub,
	       count(*) AS n, sum(f.val) AS s
	FROM t_facts_10g f
	JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2
	ORDER BY 1, 2
$$, true);

-- Adversarial Negative Controls (N1, N2, N3)
SELECT * FROM pg_temp.check_10g('N1b_dist_entity_fallback', 't_facts_10g_sift', $$
	SELECT (date_trunc('day', f.event_date)::date + interval '1 year')::date AS d,
	       count(DISTINCT f.entity_id) AS n_ent
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2024-02-27' AND f.event_date <= '2024-03-02'
	GROUP BY 1
	ORDER BY 1
$$, false);

SELECT * FROM pg_temp.check_10g('N2_dst_sao_paulo_tstz_week_fallback', 't_ts_10g_sift', $$
	SELECT date_trunc('week', f.event_ts) AS w,
	       count(*) AS n, round(avg(f.val)::numeric, 6) AS a
	FROM t_ts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_ts >= '2025-01-01 00:00:00Z' AND f.event_ts < '2025-04-01 00:00:00Z'
	GROUP BY 1
	ORDER BY 1
$$, false, 'America/Sao_Paulo');

SELECT * FROM pg_temp.check_10g('N2_dst_berlin_date_utc_week_fallback', 't_facts_10g_sift', $$
	SELECT date_trunc('week', f.event_date, 'UTC') AS w,
	       count(*) AS n
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-02-01'
	GROUP BY 1
	ORDER BY 1
$$, false, 'Europe/Berlin');

SELECT * FROM pg_temp.check_10g('N3a_overlapping_case_first_match', 't_facts_10g_sift', $$
	WITH periods(period, rng) AS (
		VALUES ('y25', daterange('2025-01-01', '2025-12-31', '[]'))
	)
	SELECT p.period,
	       CASE
	         WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30' THEN 'arm1'
	         WHEN f.event_date >= '2025-04-01' AND f.event_date <= '2025-12-31' THEN 'arm2'
	         ELSE NULL
	       END AS seg,
	       count(*) AS n, sum(f.val) AS s
	FROM t_facts_10g f
	JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2
	ORDER BY 1, 2
$$, true);

SELECT * FROM pg_temp.check_10g('N3b_overlapping_case_splits_fallback', 't_facts_10g_sift', $$
	WITH periods(period, rng) AS (
		VALUES ('y25', daterange('2025-01-01', '2025-12-31', '[]'))
	)
	SELECT p.period,
	       CASE
	         WHEN f.event_date >= '2025-04-01' AND f.event_date <= '2025-06-30' THEN 'mid'
	         WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31' THEN 'outer'
	       END AS seg,
	       count(*) AS n
	FROM t_facts_10g f
	JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2
	ORDER BY 1, 2
$$, false);

SELECT * FROM pg_temp.check_10g('N3c_over_periods_max_fallback', 't_facts_10g_sift', $$
	WITH periods(period, rng) AS (
		VALUES ('y25', daterange('2025-01-01', '2025-01-20', '[]'))
	)
	SELECT p.period,
	       CASE
	         WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-01-01' THEN 1
	         WHEN f.event_date >= '2025-01-02' AND f.event_date <= '2025-01-02' THEN 2
	         WHEN f.event_date >= '2025-01-03' AND f.event_date <= '2025-01-03' THEN 3
	         WHEN f.event_date >= '2025-01-04' AND f.event_date <= '2025-01-04' THEN 4
	         WHEN f.event_date >= '2025-01-05' AND f.event_date <= '2025-01-05' THEN 5
	         WHEN f.event_date >= '2025-01-06' AND f.event_date <= '2025-01-06' THEN 6
	         WHEN f.event_date >= '2025-01-07' AND f.event_date <= '2025-01-07' THEN 7
	         WHEN f.event_date >= '2025-01-08' AND f.event_date <= '2025-01-08' THEN 8
	         WHEN f.event_date >= '2025-01-09' AND f.event_date <= '2025-01-09' THEN 9
	         WHEN f.event_date >= '2025-01-10' AND f.event_date <= '2025-01-10' THEN 10
	         WHEN f.event_date >= '2025-01-11' AND f.event_date <= '2025-01-11' THEN 11
	         WHEN f.event_date >= '2025-01-12' AND f.event_date <= '2025-01-12' THEN 12
	         WHEN f.event_date >= '2025-01-13' AND f.event_date <= '2025-01-13' THEN 13
	         WHEN f.event_date >= '2025-01-14' AND f.event_date <= '2025-01-14' THEN 14
	         WHEN f.event_date >= '2025-01-15' AND f.event_date <= '2025-01-15' THEN 15
	         WHEN f.event_date >= '2025-01-16' AND f.event_date <= '2025-01-16' THEN 16
	         ELSE 17
	       END AS d,
	       count(*) AS n
	FROM t_facts_10g f
	JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2
	ORDER BY 1, 2
$$, false);

SELECT * FROM pg_temp.check_10g('N3d_unreachable_overflow_arm_summary', 't_facts_10g_sift', $$
	WITH periods AS (
		SELECT * FROM (VALUES
			('cur',  daterange('2025-04-01', '2025-06-30', '[]'), interval '1 year'),
			('prev', daterange('2024-04-01', '2024-06-30', '[]'), interval '0 day')
		) p(period, rng, iv)
	)
	SELECT p.period,
	       ((CASE
	          WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31' THEN DATE '294276-12-31'
	          WHEN f.event_date >= '2025-04-01' AND f.event_date <= '2025-06-30' THEN DATE '2025-04-01'
	          ELSE DATE '2024-04-01'
	        END) + p.iv)::date AS bdate,
	       count(*) AS n
	FROM t_facts_10g f
	JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2
	ORDER BY 1, 2
$$, true);

SELECT * FROM pg_temp.check_10g('N3e_reachable_overflow_arm_fallback', 't_facts_10g_sift', $$
	WITH periods AS (
		SELECT * FROM (VALUES
			('empty_future', daterange('2026-06-01', '2026-06-30', '[]'), interval '1 year'),
			('prev',         daterange('2024-04-01', '2024-06-30', '[]'), interval '0 day')
		) p(period, rng, iv)
	)
	SELECT p.period,
	       ((CASE
	          WHEN f.event_date >= '2026-06-01' AND f.event_date <= '2026-06-30' THEN DATE '294276-12-31'
	          ELSE DATE '2024-04-01'
	        END) + p.iv)::date AS bdate,
	       count(*) AS n
	FROM t_facts_10g f
	JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2
	ORDER BY 1, 2
$$, false);

-- Neon Finding 3: date_trunc('day'|'week', event_date)::date + 0 must NOT misclassify grain as month
SELECT * FROM pg_temp.check_10g('NF3_day_plus_zero_count_stored', 't_facts_10g_sift', $$
	SELECT date_trunc('day', f.event_date)::date + 0 AS d, count(*) AS n
	FROM t_facts_10g f WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-01-10' GROUP BY 1 ORDER BY 1 $$, true);

-- Live L0 INSERT/DELETE/UPDATE + pair-edit overlay parity across P1, P2, P3
INSERT INTO t_facts_10g VALUES
	(20001, 1, DATE '2024-02-29', NULL, 9.5, '{"overall":9.5}'::jsonb),
	(20002, 2, DATE '2025-01-01', NULL, 8.5, '{"overall":8.5}'::jsonb),
	(20003, 1, DATE '2024-03-20', NULL, 7.5, '{"overall":7.5}'::jsonb);
DELETE FROM t_facts_10g WHERE id IN (5, 100);
UPDATE t_facts_10g SET event_date = DATE '2024-02-28', val = 9.0, doc = '{"overall":9.0}'::jsonb WHERE id = 1;

SELECT * FROM pg_temp.check_10g('P1_live_l0_dv', 't_facts_10g_sift', $$
	SELECT (date_trunc('day', f.event_date)::date + interval '1 year')::date AS d,
	       count(*) AS n, sum(f.val) AS s,
	       count(f.id) FILTER (WHERE (f.doc->>'overall')::float8 >= 8.0) AS bins_hi
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2024-02-27' AND f.event_date <= '2024-03-02'
	GROUP BY 1
	ORDER BY 1
$$, true);

SELECT * FROM pg_temp.check_10g('P2_live_l0_dv', 't_facts_10g_sift', $$
	SELECT (date_trunc('week', f.event_date)::date + interval '1 year')::date AS w,
	       count(*) AS n, sum(f.val) AS s
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2024-02-20' AND f.event_date <= '2025-01-10'
	GROUP BY 1
	ORDER BY 1
$$, true);

INSERT INTO t_gm_10g VALUES (10, 4, NULL);
SELECT * FROM pg_temp.check_10g('P3_live_pair_edit_rte_cte', 't_facts_10g_sift', $$
	WITH periods AS (
		VALUES
			('cur',  daterange('2025-01-01', '2025-12-31', '[]'), interval '0 day'),
			('prev', daterange('2024-01-01', '2024-12-31', '[]'), interval '1 year')
	),
	agg AS (
		SELECT p.column1 AS period,
		       ((CASE
		          WHEN f.event_date >= '2024-01-01' AND f.event_date <= '2024-03-19' THEN DATE '2024-01-01'
		          WHEN f.event_date >= '2024-03-20' AND f.event_date <= '2024-06-20' THEN DATE '2024-03-20'
		          WHEN f.event_date >= '2024-06-21' AND f.event_date <= '2024-09-21' THEN DATE '2024-06-21'
		          WHEN f.event_date >= '2024-09-22' AND f.event_date <= '2024-12-31' THEN DATE '2024-09-22'
		          WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-19' THEN DATE '2025-01-01'
		          WHEN f.event_date >= '2025-03-20' AND f.event_date <= '2025-06-20' THEN DATE '2025-03-20'
		          WHEN f.event_date >= '2025-06-21' AND f.event_date <= '2025-09-21' THEN DATE '2025-06-21'
		          WHEN f.event_date >= '2025-09-22' AND f.event_date <= '2025-12-31' THEN DATE '2025-09-22'
		        END) + p.column3)::date AS bdate,
		       count(*) AS n, round(avg(f.val)::numeric, 6) AS a
		FROM t_facts_10g f
		JOIN periods p ON f.event_date <@ p.column2
		WHERE f.deleted_at IS NULL
		  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY 1, 2
	)
	SELECT a.period, a.bdate, a.n, a.a
	FROM agg a
	JOIN periods p2 ON p2.column1 = a.period
	ORDER BY 1, 2
$$, true);

-- Representative N1c boundary shift parity + overflow error parity on max date
INSERT INTO t_facts_10g VALUES
	(20004, 1, DATE '294275-12-15', NULL, 6.0, '{"overall":6.0}'::jsonb),
	(20005, 1, DATE '294276-06-15', NULL, 6.0, '{"overall":6.0}'::jsonb);
SELECT * FROM pg_temp.check_10g('N1c_boundary_294275_shift_ok', 't_facts_10g_sift', $$
	SELECT (date_trunc('day', f.event_date)::date + interval '1 year')::date AS d,
	       count(*) AS n
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '294275-12-01' AND f.event_date <= '294275-12-31'
	GROUP BY 1
	ORDER BY 1
$$, false);

DO $$
DECLARE
	sift_err text;
	pg_err text;
BEGIN
	BEGIN
		PERFORM (date_trunc('day', f.event_date)::date + interval '1 year')::date
		FROM t_facts_10g f
		WHERE f.deleted_at IS NULL
		  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
		  AND f.event_date >= '294276-06-01'
		GROUP BY 1;
	EXCEPTION WHEN OTHERS THEN
		sift_err := SQLSTATE;
	END;
	SET LOCAL sift.enable_agg = off;
	BEGIN
		PERFORM (date_trunc('day', f.event_date)::date + interval '1 year')::date
		FROM t_facts_10g f
		WHERE f.deleted_at IS NULL
		  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
		  AND f.event_date >= '294276-06-01'
		GROUP BY 1;
	EXCEPTION WHEN OTHERS THEN
		pg_err := SQLSTATE;
	END;
	IF sift_err IS DISTINCT FROM pg_err OR sift_err IS NULL THEN
		RAISE EXCEPTION 'N1c overflow error mismatch: sift=% pg=%', sift_err, pg_err;
	END IF;
	RAISE NOTICE 'N1c_overflow_error_parity: ok (sqlstate=%)', sift_err;
END $$;

-- Finding 1: day/week + COUNT(DISTINCT entity_id) [FILTER ...] must refuse Sift Scope Summary at plan time (never runtime-fallback to PG Seq Scan)
CREATE FUNCTION pg_temp.check_no_scope_summary(label text, q text)
RETURNS TABLE(test_case text, ok boolean) LANGUAGE plpgsql AS $$
DECLARE
	p text;
	plan text := '';
	sift_rows jsonb;
	pg_rows jsonb;
BEGIN
	SET LOCAL sift.enable_agg = on;
	FOR p IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		plan := plan || p || E'\n';
	END LOOP;
	IF plan LIKE '%Sift Scope Summary%' THEN
		RAISE EXCEPTION '% picked Sift Scope Summary instead of refusing at plan time: %', label, plan;
	END IF;
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (' || q || ') t' INTO sift_rows;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (' || q || ') t' INTO pg_rows;
	SET LOCAL sift.enable_agg = on;
	IF sift_rows IS DISTINCT FROM pg_rows THEN
		RAISE EXCEPTION '% parity mismatch: sift=% pg=%', label, sift_rows, pg_rows;
	END IF;
	RETURN QUERY SELECT label, true;
END $$;

SELECT * FROM pg_temp.check_no_scope_summary('F1_day_dist_entity_plan_refusal', $$
	SELECT date_trunc('day', f.event_date)::date AS d,
	       count(DISTINCT f.entity_id) AS n_ent,
	       count(DISTINCT f.entity_id) FILTER (WHERE f.val IS NOT NULL) AS n_ent_flt
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-01-31'
	GROUP BY 1
	ORDER BY 1
$$);

SELECT * FROM pg_temp.check_no_scope_summary('F1_week_dist_entity_plan_refusal', $$
	SELECT date_trunc('week', f.event_date)::date AS w,
	       count(DISTINCT f.entity_id) AS n_ent,
	       count(DISTINCT f.entity_id) FILTER (WHERE f.val IS NOT NULL) AS n_ent_flt
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31'
	GROUP BY 1
	ORDER BY 1
$$);

-- Finding 2: CoerceViaIO(CaseExpr(text) -> date) unshifted, omitted ELSE, shifted (+ p.iv), and invalid-date parity
SELECT * FROM pg_temp.check_10g('F2_coerce_case_text_to_date_unshifted', 't_facts_10g_sift', $$
	WITH periods(period, rng) AS (
		VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))
	)
	SELECT p.period,
	       CAST(CASE
	         WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30' THEN '2025-01-01'
	         WHEN f.event_date >= '2025-07-01' AND f.event_date <= '2025-09-30' THEN '2025-07-01'
	         ELSE NULL
	       END AS date) AS bdate,
	       count(*) AS n, round(avg(f.val)::numeric, 6) AS a
	FROM t_facts_10g f
	JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2
	ORDER BY 1, 2
$$, true);

SELECT * FROM pg_temp.check_10g('F2_coerce_case_text_to_date_omitted_else', 't_facts_10g_sift', $$
	SELECT CAST(CASE
	         WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31' THEN '2025-01-01'
	         WHEN f.event_date >= '2025-04-01' AND f.event_date <= '2025-06-30' THEN '2025-04-01'
	       END AS date) AS bdate,
	       count(*) AS n
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1
$$, true);

SELECT * FROM pg_temp.check_10g('F2_coerce_case_text_to_date_shifted', 't_facts_10g_sift', $$
	WITH periods AS (
		SELECT * FROM (VALUES
			('cur',  daterange('2025-01-01', '2025-12-31', '[]'), interval '0 day'),
			('prev', daterange('2024-01-01', '2024-12-31', '[]'), interval '1 year')
		) p(period, rng, iv)
	)
	SELECT p.period,
	       CAST((CAST(CASE
	         WHEN f.event_date >= '2024-01-01' AND f.event_date <= '2024-06-30' THEN '2024-01-01'
	         WHEN f.event_date >= '2024-07-01' AND f.event_date <= '2024-12-31' THEN '2024-07-01'
	         WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30' THEN '2025-01-01'
	         WHEN f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31' THEN '2025-07-01'
	         ELSE NULL::text
	       END AS date) + p.iv) AS date) AS bdate,
	       count(*) AS n, round(avg(f.val)::numeric, 6) AS a
	FROM t_facts_10g f
	JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2
	ORDER BY 1, 2
$$, true);

-- Adversarial F2: invalid date strings fail closed with exact PG error parity (reachable) & success parity (unreachable)
SELECT * FROM pg_temp.check_10g('F2_adv_unreachable_invalid_date_fallback', 't_facts_10g_sift', $$
	WITH periods(period, rng) AS (
		VALUES ('cur', daterange('2025-01-01', '2025-06-30', '[]'))
	)
	SELECT p.period,
	       CAST(CASE
	         WHEN f.event_date >= '2026-01-01' AND f.event_date <= '2026-01-31' THEN '2024-02-30'
	         WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30' THEN '2025-01-01'
	       END AS date) AS bdate,
	       count(*) AS n
	FROM t_facts_10g f
	JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2
	ORDER BY 1, 2
$$, false);

CREATE FUNCTION pg_temp.check_err_10g(label text, q text)
RETURNS TABLE(test_case text, ok boolean, sqlstate text) LANGUAGE plpgsql AS $$
DECLARE
	s1 text := 'OK';
	s2 text := 'OK';
BEGIN
	BEGIN
		SET LOCAL sift.enable_agg = on;
		EXECUTE q;
	EXCEPTION WHEN OTHERS THEN
		s1 := SQLSTATE;
	END;
	BEGIN
		SET LOCAL sift.enable_agg = off;
		EXECUTE q;
	EXCEPTION WHEN OTHERS THEN
		s2 := SQLSTATE;
	END;
	SET LOCAL sift.enable_agg = on;
	IF s1 IS DISTINCT FROM s2 OR s1 = 'OK' THEN
		RAISE EXCEPTION '% error parity mismatch: sift=% pg=%', label, s1, s2;
	END IF;
	RETURN QUERY SELECT label, true, s1;
END $$;

SELECT * FROM pg_temp.check_err_10g('F2_adv_reachable_not_a_date_err', $$
	SELECT CAST(CASE
	         WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31' THEN 'not-a-date'
	         ELSE '2025-04-01'
	       END AS date) AS bdate,
	       count(*) AS n
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30'
	GROUP BY 1
$$);

-- Finding 3: Companion JSONBOID derived label over the same CASE WHEN t >= ... arms
SELECT * FROM pg_temp.check_10g('F3_companion_jsonb_label_summary', 't_facts_10g_sift', $$
	WITH periods(period, rng) AS (
		VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))
	)
	SELECT p.period,
	       CASE
	         WHEN (CASE
	                 WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30' THEN 's1'
	                 WHEN f.event_date >= '2025-07-01' AND f.event_date <= '2025-09-30' THEN 's2'
	                 ELSE NULL
	               END) IS NOT NULL
	         THEN jsonb_build_object(
	                'name', CASE
	                          WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30' THEN 's1'
	                          WHEN f.event_date >= '2025-07-01' AND f.event_date <= '2025-09-30' THEN 's2'
	                          ELSE NULL
	                        END,
	                'year', CASE
	                          WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30' THEN 2025
	                          WHEN f.event_date >= '2025-07-01' AND f.event_date <= '2025-09-30' THEN 2025
	                          ELSE NULL
	                        END)
	         ELSE NULL
	       END AS meta,
	       count(*) AS n, round(avg(f.val)::numeric, 6) AS a
	FROM t_facts_10g f
	JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2
	ORDER BY 1, 2
$$, true);

-- Adversarial F3: raising jsonb_build_object(NULL, 1) and non-time Var fail closed with exact PG parity
SELECT * FROM pg_temp.check_err_10g('F3_adv_jsonb_null_key_err', $$
	WITH periods(period, rng) AS (
		VALUES ('cur', daterange('2025-01-01', '2025-06-30', '[]'))
	)
	SELECT p.period,
	       CASE
	         WHEN (CASE WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30' THEN 's1' END) IS NOT NULL
	         THEN jsonb_build_object(NULL, 1)
	         ELSE NULL
	       END AS meta,
	       count(*) AS n
	FROM t_facts_10g f
	JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2
$$);

SELECT * FROM pg_temp.check_10g('F3_adv_non_time_var_fallback', 't_facts_10g_sift', $$
	WITH periods(period, rng) AS (
		VALUES ('cur', daterange('2025-01-01', '2025-06-30', '[]'))
	)
	SELECT p.period,
	       jsonb_build_object(
	         'name', CASE WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30' THEN 's1' END,
	         'ent', f.entity_id
	       ) AS meta,
	       count(*) AS n
	FROM t_facts_10g f
	JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2
	ORDER BY 1, 2
$$, false);

-- Neon Blocking Root Cause: unbounded daterange + CASE, and +/-infinity timestamp boundaries
SELECT * FROM pg_temp.check_10g('N4a_unbounded_daterange_case_fallback', 't_facts_10g_sift', $$
	WITH periods(period, rng) AS (
		VALUES ('lo_open', daterange(NULL, '2024-06-30', '[]')),
		       ('hi_open', daterange('2025-07-01', NULL, '[]'))
	)
	SELECT p.period,
	       CASE
	         WHEN f.event_date >= '2024-01-01' AND f.event_date <= '2024-12-31' THEN 'y24'
	         ELSE 'y25'
	       END AS yr,
	       count(*) AS n
	FROM t_facts_10g f
	JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2
	ORDER BY 1, 2
$$, false);

CREATE TABLE t_inf_10g (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_ts timestamp NOT NULL,
	val float8
) WITH (autovacuum_enabled = false);
INSERT INTO t_inf_10g VALUES
	(1, 1, '-infinity'::timestamp, 1.0),
	(2, 1, TIMESTAMP '2025-01-15 12:00:00', 2.0),
	(3, 1, TIMESTAMP '294276-12-31 23:59:59.999999', 3.0),
	(4, 1, 'infinity'::timestamp, 4.0);
VACUUM (FREEZE, ANALYZE) t_inf_10g;
CREATE INDEX t_inf_10g_sift ON t_inf_10g USING sift_col (id, entity_id, event_ts, val)
	WITH (key_order = 'entity_id, event_ts', scope = 'group_id: entity_id -> t_gm_10g(entity_id, group_id) using t_gm_10g_active max_multiplicity(3)');

SELECT * FROM pg_temp.check_10g('N4b_strict_gt_max_ts_inf_fallback', 't_inf_10g_sift', $$
	SELECT CASE
	         WHEN f.event_ts > '294276-12-31 23:59:59.999999'::timestamp THEN 'inf'
	         ELSE 'fin'
	       END AS seg,
	       count(*) AS n, sum(f.val) AS s
	FROM t_inf_10g f
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_ts >= '2025-01-01 00:00:00'::timestamp
	GROUP BY 1
	ORDER BY 1
$$, false);

SELECT * FROM pg_temp.check_10g('N4c_le_max_ts_else_inf_fallback', 't_inf_10g_sift', $$
	SELECT CASE
	         WHEN f.event_ts <= '294276-12-31 23:59:59.999999'::timestamp THEN 'finite'
	         ELSE 'inf'
	       END AS seg,
	       count(*) AS n, sum(f.val) AS s
	FROM t_inf_10g f
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_ts >= '2025-01-01 00:00:00'::timestamp
	GROUP BY 1
	ORDER BY 1
$$, false);

SELECT * FROM pg_temp.check_10g('N4d_ge_min_ts_else_neginf_fallback', 't_inf_10g_sift', $$
	SELECT CASE
	         WHEN f.event_ts >= '4714-11-24 00:00:00 BC'::timestamp THEN 'finite'
	         ELSE 'neg_inf'
	       END AS seg,
	       count(*) AS n, sum(f.val) AS s
	FROM t_inf_10g f
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_ts <= '2025-12-31 00:00:00'::timestamp
	GROUP BY 1
	ORDER BY 1
$$, false);

SELECT * FROM pg_temp.check_10g('F2_map_each_orm_subquery_values_periods', 't_facts_10g_sift', $$
	WITH periods AS (
		SELECT * FROM (VALUES
			('cur',  daterange('2025-07-01', '2025-12-31', '[]')),
			('prev', daterange('2025-01-01', '2025-06-30', '[]'))
		) p(period, rng)
	)
	SELECT p.period, m.k, count(*) AS n, round(avg((m.v #>> '{}')::float8)::numeric, 6) AS a
	FROM t_facts_10g f
	JOIN periods p ON f.event_date <@ p.rng
	CROSS JOIN LATERAL jsonb_each(f.doc) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2
	ORDER BY 1, 2
$$, true);

-- Item 2: per=month/quarter/year + periods p.iv + adversarial NULL / ungrouped period
SELECT * FROM pg_temp.check_10g('P4_per_month_periods_iv', 't_facts_10g_sift', $$
	WITH periods AS (SELECT * FROM (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'), interval '0 day'),
	                                       ('prev', daterange('2024-01-01', '2024-12-31', '[]'), interval '1 year')) p(period, rng, iv))
	SELECT p.period, CAST((CAST(date_trunc('month', f.event_date) AS date) + p.iv) AS date) AS bdate,
	       count(*) AS n, round(avg(f.val)::numeric, 6) AS a, count(DISTINCT f.entity_id) AS ne
	FROM t_facts_10g f JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2 ORDER BY 1, 2 $$, true);
SELECT * FROM pg_temp.check_10g('P4_per_quarter_periods_iv_mi', 't_facts_10g_sift', $$
	WITH periods AS (SELECT * FROM (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'), interval '0 day'),
	                                       ('prev', daterange('2024-01-01', '2024-12-31', '[]'), interval '-1 year')) p(period, rng, iv))
	SELECT p.period, CAST((CAST(date_trunc('quarter', f.event_date) AS date) - p.iv) AS date) AS bdate,
	       count(*) AS n, count(DISTINCT f.entity_id) AS ne
	FROM t_facts_10g f JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2 ORDER BY 1, 2 $$, true);
SELECT * FROM pg_temp.check_10g('P4_per_year_periods_iv', 't_facts_10g_sift', $$
	WITH periods AS (SELECT * FROM (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'), interval '0 day'),
	                                       ('prev', daterange('2024-01-01', '2024-12-31', '[]'), interval '1 year')) p(period, rng, iv))
	SELECT p.period, CAST((CAST(date_trunc('year', f.event_date) AS date) + p.iv) AS date) AS bdate,
	       count(*) AS n, count(DISTINCT f.entity_id) AS ne
	FROM t_facts_10g f JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2 ORDER BY 1, 2 $$, true);
SELECT * FROM pg_temp.check_10g('N5_periods_null_iv_fallback', 't_facts_10g_sift', $$
	WITH periods AS (SELECT * FROM (VALUES ('cur', daterange('2025-01-01', '2025-06-30', '[]'), interval '0 day'),
	                                       ('nul', daterange('2024-01-01', '2024-06-30', '[]'), NULL::interval)) p(period, rng, iv))
	SELECT p.period, CAST((CAST(date_trunc('month', f.event_date) AS date) + p.iv) AS date) AS bdate, count(*) AS n
	FROM t_facts_10g f JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2 ORDER BY 1, 2 NULLS FIRST $$, false);
SELECT * FROM pg_temp.check_10g('N5_periods_iv_no_period_group_fallback', 't_facts_10g_sift', $$
	WITH periods AS (SELECT * FROM (VALUES ('cur', daterange('2025-01-01', '2025-06-30', '[]'), interval '0 day'),
	                                       ('prev', daterange('2024-01-01', '2024-06-30', '[]'), interval '1 year')) p(period, rng, iv))
	SELECT CAST((CAST(date_trunc('month', f.event_date) AS date) + p.iv) AS date) AS bdate, count(*) AS n
	FROM t_facts_10g f JOIN periods p ON f.event_date <@ p.rng
	WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1 ORDER BY 1 $$, false);
-- Neon Findings 1, 2, 3 adversarial regression tests
BEGIN;
SET LOCAL DateStyle = 'SQL, DMY';
SELECT * FROM pg_temp.check_10g('NF1_datestyle_dmy_fallback', 't_facts_10g_sift', $$
	SELECT CAST(CASE WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31' THEN '01/02/2025'
	                 ELSE '2025-04-01' END AS date) AS bdate, count(*) AS n
	FROM t_facts_10g f WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30' GROUP BY 1 ORDER BY 1 $$, false);
COMMIT;
SELECT * FROM pg_temp.check_10g('NF1_formfeed_today_fallback', 't_facts_10g_sift', $$
	SELECT CAST(CASE WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31' THEN E'\ftoday'
	                 ELSE '2025-04-01' END AS date) AS bdate, count(*) AS n
	FROM t_facts_10g f WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30' GROUP BY 1 ORDER BY 1 $$, false);
BEGIN;
SET LOCAL extra_float_digits = -3;
PREPARE p_nf2_f8 AS SELECT jsonb_build_object('v', CASE WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30' THEN 0.1234567890123456::float8 END) AS meta, count(*) AS n
	FROM t_facts_10g f WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10) AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30' GROUP BY 1 ORDER BY 1;
EXECUTE p_nf2_f8;
SET LOCAL extra_float_digits = 0;
EXECUTE p_nf2_f8;
DEALLOCATE p_nf2_f8;
SELECT * FROM pg_temp.check_10g('NF2_jsonb_float8_efd_fallback', 't_facts_10g_sift', $$
	SELECT jsonb_build_object('v', CASE WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30'
	                                    THEN 0.1234567890123456::float8 END) AS meta, count(*) AS n
	FROM t_facts_10g f WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30' GROUP BY 1 ORDER BY 1 $$, false);
COMMIT;
SELECT * FROM pg_temp.check_10g('NF2_coerce_daterange_text_fallback', 't_facts_10g_sift', $$
	SELECT jsonb_build_object('r', CASE WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30'
	                                    THEN daterange('2025-01-01', '2025-06-30', '[]')::text END) AS meta, count(*) AS n
	FROM t_facts_10g f WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30' GROUP BY 1 ORDER BY 1 $$, false);
SELECT * FROM pg_temp.check_no_scope_summary('NF3_day_plus_zero_dist_ent_refuse', $$
	SELECT date_trunc('day', f.event_date)::date + 0 AS d, count(DISTINCT f.entity_id) AS n_ent
	FROM t_facts_10g f WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-01-31' GROUP BY 1 ORDER BY 1 $$);
SELECT * FROM pg_temp.check_no_scope_summary('NF3_week_plus_zero_dist_ent_refuse', $$
	SELECT date_trunc('week', f.event_date)::date + 0 AS w, count(DISTINCT f.entity_id) AS n_ent
	FROM t_facts_10g f WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31' GROUP BY 1 ORDER BY 1 $$);

DROP TABLE t_inf_10g, t_ts_10g, t_facts_10g, t_gm_10g;
