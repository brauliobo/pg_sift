-- Track G: Full OLAP summary coverage & large-member / IN-list fast paths.
-- Strictly generic OLAP schema: facts, entities, entity_groups, dims, metrics, event_date, excl_col.
\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
DO $$ BEGIN IF current_setting('sift.async_maintenance', true) IS NOT NULL THEN PERFORM set_config('sift.async_maintenance', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (group_id, entity_id)
) WITH (autovacuum_enabled = false);
CREATE INDEX entity_groups_journal ON entity_groups USING sift_col (entity_id, group_id)
	WITH (track_changes = 'ctid');

-- Small groups 1..4 (30 entities each, with overlap in group 3) + large group 99 (6000 entities)
INSERT INTO entity_groups SELECT e, 1 + (e - 1) / 30 FROM generate_series(1, 120) e;
INSERT INTO entity_groups SELECT e, 3 FROM generate_series(1, 5) e;
INSERT INTO entity_groups SELECT e, 99 FROM generate_series(1001, 7000) e;

CREATE TABLE entities (
	entity_id int PRIMARY KEY,
	tier int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO entities SELECT e, CASE WHEN e <= 120 THEN 1 ELSE 2 END FROM generate_series(1, 7000) e;

CREATE TABLE dims (
	id int PRIMARY KEY,
	name text NOT NULL,
	enabled bool NOT NULL
) WITH (autovacuum_enabled = false);

-- Intentionally include duplicate d.name ('cat_dup') across two d.id values (9 and 10)
INSERT INTO dims
SELECT d,
       CASE WHEN d IN (9, 10) THEN 'cat_dup' ELSE 'cat_' || d END,
       (d % 2 = 1)
FROM generate_series(1, 10) d;

-- Non-unique dim table to verify safety guard (must NOT collapse duplicate PK rows)
CREATE TABLE dims_nonuniq (
	id int NOT NULL,
	name text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO dims_nonuniq VALUES (1, 'dup_a'), (1, 'dup_a'), (2, 'single_b');

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	dim_id int,
	channel text,
	flag bool,
	event_date timestamp,
	excl_col timestamp,
	amount int,
	metrics jsonb
) WITH (autovacuum_enabled = false);

-- 12,000 rows spanning 2024-01 through 2025-12 for groups 1..4 plus rows for group 99
INSERT INTO facts
SELECT i,
       CASE WHEN i <= 9600 THEN 1 + (i % 120) ELSE 1001 + ((i - 9601) * 3) % 6000 END,
       CASE WHEN i % 29 = 0 THEN NULL ELSE 1 + (i % 10) END,
       CASE WHEN i % 23 = 0 THEN NULL ELSE (ARRAY['web','app','api','pos'])[1 + (i % 4)] END,
       CASE WHEN i % 17 = 0 THEN NULL ELSE (i % 3 = 0) END,
       TIMESTAMP '2024-01-01 00:00:00' + ((i % 730) * interval '1 day') + ((i % 24) * interval '1 hour'),
       CASE WHEN i % 50 = 0 THEN TIMESTAMP '2025-06-01 00:00:00' ELSE NULL END,
       CASE WHEN i % 19 = 0 THEN NULL ELSE (i % 40) - 5 END,
       jsonb_build_object(
           'k', ((i % 16) * 0.25)::float8,
           'm', ((i % 8) * 0.5)::float8,
           'n', (i % 11)
       )
FROM generate_series(1, 12000) i;

CREATE INDEX facts_scope ON facts USING sift_col
	(id, entity_id, dim_id, channel, flag, event_date, excl_col, amount, metrics)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'metrics.k float8, metrics.m float8, metrics.n int8',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
ANALYZE entity_groups, entities, dims, dims_nonuniq, facts;

CREATE FUNCTION pg_temp.plan_of(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE result jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO result;
	RETURN result->0->'Plan';
END $$;

CREATE FUNCTION pg_temp.same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'SELECT coalesce(string_agg(x::text, ''|'' ORDER BY x::text), ''<empty>'') FROM (' || q || ') x' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(string_agg(x::text, ''|'' ORDER BY x::text), ''<empty>'') FROM (' || q || ') x' INTO b;
	SET LOCAL sift.enable_agg = on;
	RETURN a IS NOT DISTINCT FROM b;
END $$;

CREATE FUNCTION pg_temp.same_ordered(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'SELECT coalesce(string_agg(x::text, ''|''), ''<empty>'') FROM (' || q || ') x' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(string_agg(x::text, ''|''), ''<empty>'') FROM (' || q || ') x' INTO b;
	SET LOCAL sift.enable_agg = on;
	RETURN a IS NOT DISTINCT FROM b;
END $$;

CREATE FUNCTION pg_temp.check_summary(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE p jsonb;
BEGIN
	p := pg_temp.plan_of(q);
	RETURN jsonb_path_exists(p, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
		AND jsonb_path_exists(p, '$.**."Scope Source" ? (@ == "Stored summary")')
		AND NOT jsonb_path_exists(p, '$.**."Scope Fallback"')
		AND pg_temp.same(q);
END $$;

CREATE FUNCTION pg_temp.check_topn(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE p jsonb;
BEGIN
	p := pg_temp.plan_of(q);
	RETURN jsonb_path_exists(p, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
		AND jsonb_path_exists(p, '$.**."Scope Source" ? (@ == "Stored Top-N")')
		AND NOT jsonb_path_exists(p, '$.**."Scope Fallback"')
		AND pg_temp.same_ordered(q);
END $$;

-- 1. AVG((metrics->>'k')::numeric) / ::float8 over BOTH SIFT_COLS_F8 and SIFT_COLS_INT leaves
SELECT label, pg_temp.check_summary(q) AS ok FROM (VALUES
	('1a_avg_numeric_f8_map',
	 'SELECT pg_typeof(avg((f.metrics->>''k'')::numeric)), avg((f.metrics->>''k'')::numeric), avg((f.metrics->>''m'')::float8), count((f.metrics->>''k'')::numeric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1'),
	('1b_avg_numeric_f8_monthly',
	 'SELECT date_trunc(''month'', f.event_date), avg((f.metrics->>''k'')::numeric), avg((f.metrics->>''m'')::float8) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 GROUP BY 1'),
	('1c_avg_float8_int_and_f8_dim',
	 'SELECT f.channel, avg((f.metrics->>''n'')::float8), avg((f.metrics->>''n'')::numeric), avg((f.metrics->>''k'')::numeric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 GROUP BY 1'),
	('1d_sum_minmax_numeric_f8',
	 'SELECT trim_scale(sum((f.metrics->>''k'')::numeric)), trim_scale(min((f.metrics->>''k'')::numeric)), trim_scale(max((f.metrics->>''k'')::numeric)) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1')
) t(label, q) ORDER BY label;

-- 2. Date expressions: event_date::date >= / <= / > / <, date_trunc('day', event_date), and upper-only (< ...)
SELECT label, pg_temp.check_summary(q) AS ok FROM (VALUES
	('2a_cast_date_ge_le',
	 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date::date >= DATE ''2024-06-10'' AND f.event_date::date <= DATE ''2024-09-15'''),
	('2b_cast_date_gt_lt',
	 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date::date > DATE ''2024-06-10'' AND f.event_date::date < DATE ''2024-09-15'''),
	('2c_date_trunc_day_bound',
	 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND date_trunc(''day'', f.event_date) >= TIMESTAMP ''2024-07-01 00:00:00'' AND date_trunc(''day'', f.event_date) <= TIMESTAMP ''2024-08-15 00:00:00'''),
	('2d_upper_only_lt',
	 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date < TIMESTAMP ''2024-06-15 12:00:00'''),
	('2e_upper_only_cast_le',
	 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date::date <= DATE ''2024-05-20''')
) t(label, q) ORDER BY label;

-- 3. GROUP BY date_trunc('year', event_date) and GROUP BY date_trunc('day', event_date)
SELECT label, pg_temp.check_summary(q) AS ok FROM (VALUES
	('3a_group_year',
	 'SELECT date_trunc(''year'', f.event_date), count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 GROUP BY 1'),
	('3b_group_year_excl',
	 'SELECT date_trunc(''year'', f.event_date), count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.excl_col IS NULL GROUP BY 1'),
	('3c_group_year_ranged',
	 'SELECT date_trunc(''year'', f.event_date), count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date >= TIMESTAMP ''2024-06-15'' AND f.event_date < TIMESTAMP ''2025-07-10'' GROUP BY 1'),
	('3d_group_day_ranged',
	 'SELECT date_trunc(''day'', f.event_date), count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date >= TIMESTAMP ''2025-03-10'' AND f.event_date < TIMESTAMP ''2025-04-05'' GROUP BY 1'),
	('3e_group_day_excl',
	 'SELECT date_trunc(''day'', f.event_date), count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.excl_col IS NULL AND f.event_date >= TIMESTAMP ''2025-03-10'' AND f.event_date < TIMESTAMP ''2025-03-25'' GROUP BY 1'),
	('3f_group_day_cast_date',
	 'SELECT date_trunc(''day'', f.event_date)::date, count(*) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date >= TIMESTAMP ''2025-03-10'' AND f.event_date < TIMESTAMP ''2025-03-20'' GROUP BY 1')
) t(label, q) ORDER BY label;

-- 4. SELECT d.name, COUNT(*) ... JOIN dims d ... GROUP BY d.name (including duplicate names, dim filter & non-unique guard)
SELECT label, pg_temp.check_summary(q) AS ok FROM (VALUES
	('4a_join_dims_group_name',
	 'SELECT d.name, count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id JOIN dims d ON d.id = f.dim_id WHERE g.group_id = 1 GROUP BY d.name'),
	('4b_join_dims_group_name_filter',
	 'SELECT d.name, count(*), avg(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id JOIN dims d ON d.id = f.dim_id WHERE g.group_id = 3 AND d.enabled = true AND f.excl_col IS NULL GROUP BY d.name'),
	('4c_join_dims_group_key_and_name',
	 'SELECT g.group_id, d.name, count(*) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id JOIN dims d ON d.id = f.dim_id WHERE g.group_id IN (1, 2) GROUP BY g.group_id, d.name'),
	('4d_join_dims_group_name_multi_merged',
	 'SELECT d.name, count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id JOIN dims d ON d.id = f.dim_id WHERE g.group_id IN (1, 2) GROUP BY d.name')
) t(label, q) ORDER BY label;

-- Non-unique dim table must NOT use summary rewrite (join duplicates rows) and must keep exact parity
SELECT NOT jsonb_path_exists(
	pg_temp.plan_of('SELECT d.name, count(*) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id JOIN dims_nonuniq d ON d.id = f.dim_id WHERE g.group_id = 1 GROUP BY d.name'),
	'$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")'
) AND pg_temp.same(
	'SELECT d.name, count(*) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id JOIN dims_nonuniq d ON d.id = f.dim_id WHERE g.group_id = 1 GROUP BY d.name'
) AS nonuniq_dim_guard_ok;

-- 5. FILTER (WHERE dim = 'x') and dim = 'x' with multi-month date range
SELECT label, pg_temp.check_summary(q) AS ok FROM (VALUES
	('5a_filter_where_dim_str',
	 'SELECT count(*), count(*) FILTER (WHERE f.channel = ''web''), sum(f.amount) FILTER (WHERE f.channel = ''app''), count(*) FILTER (WHERE f.channel <> ''pos''), count(*) FILTER (WHERE f.channel IS NULL) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1'),
	('5b_filter_where_dim_int_bool',
	 'SELECT count(*) FILTER (WHERE f.dim_id = 1), count(*) FILTER (WHERE f.dim_id IS NOT NULL) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1'),
	('5c_dim_multimonth_range',
	 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.channel = ''web'' AND f.event_date >= TIMESTAMP ''2024-03-15'' AND f.event_date < TIMESTAMP ''2025-09-10'''),
	('5d_dim_upper_only_range',
	 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.channel = ''app'' AND f.event_date < TIMESTAMP ''2024-09-10''')
) t(label, q) ORDER BY label;

-- 6. Top-N under DUAL_EXCL (nullable event_date -> exercises time_never_null + excl_time_never_null) and group_id = ANY(small_list) projecting g.group_id
SELECT label, pg_temp.check_topn(q) AS ok FROM (VALUES
	('6a_topn_dual_excl_unfiltered',
	 'SELECT f.id, f.event_date, f.amount FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 ORDER BY f.event_date DESC, f.id DESC LIMIT 20'),
	('6b_topn_dual_excl_live',
	 'SELECT f.id, f.event_date, f.amount FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.excl_col IS NULL ORDER BY f.event_date DESC, f.id DESC LIMIT 20'),
	('6c_topn_multi_key_project_gid',
	 'SELECT g.group_id, f.id, f.event_date FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = ANY(ARRAY[1, 2, 3]) ORDER BY f.event_date DESC, f.id DESC LIMIT 20'),
	('6d_topn_multi_key_excl_live',
	 'SELECT g.group_id, f.id, f.event_date FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = ANY(ARRAY[1, 2, 3]) AND f.excl_col IS NULL ORDER BY f.event_date DESC, f.id DESC LIMIT 20')
) t(label, q) ORDER BY label;

-- 5e. Pair-edit by_month (single and multi-group pair edits)
INSERT INTO entity_groups VALUES (121, 1);
DELETE FROM entity_groups WHERE group_id = 2 AND entity_id = 31;
INSERT INTO facts VALUES (20001, 121, 1, 'web', true, TIMESTAMP '2026-01-15 10:00:00', NULL, 77, '{"k":2.5,"m":1.5,"n":4}');

SELECT label, pg_temp.check_summary(q) AS ok FROM (VALUES
	('5e_pair_edit_by_month_single',
	 'SELECT date_trunc(''month'', f.event_date), count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 GROUP BY 1'),
	('5f_pair_edit_by_month_multi',
	 'SELECT g.group_id, date_trunc(''month'', f.event_date), count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id IN (1, 2) GROUP BY 1, 2')
) t(label, q) ORDER BY label;

-- 7. Large IN (5000 ints), large-group (6000 members) streaming hash filter, large join pushdown & work_mem fallback
--    EXPLAIN JSON assertions prove each fast path / fallback actually fired alongside exact parity.
CREATE TABLE entities_nonuniq (
	entity_id int NOT NULL,
	tier int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO entities_nonuniq SELECT entity_id, tier FROM entities;
ANALYZE entities_nonuniq;

WITH p AS (
	SELECT pg_temp.plan_of('SELECT count(*), sum(amount) FROM facts WHERE entity_id = ANY(ARRAY(SELECT generate_series(1001, 6000)))') AS plan
)
SELECT jsonb_path_exists(plan, '$.**."Custom Plan Provider" ? (@ == "Sift Aggregate")')
       AND jsonb_path_exists(plan, '$.**."Pushed Filter" ? (@ like_regex "ANY")') AS in_5000_plan_ok,
       pg_temp.same('SELECT count(*), sum(amount) FROM facts WHERE entity_id = ANY(ARRAY(SELECT generate_series(1001, 6000)))') AS in_5000_parity
FROM p;

WITH p AS (
	SELECT pg_temp.plan_of('SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 99 AND f.amount > 10') AS plan
)
SELECT jsonb_path_exists(plan, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Scan")')
       AND jsonb_path_exists(plan, '$.**."Scope Source" ? (@ == "Member scan")')
       AND jsonb_path_exists(plan, '$.**."Scope Members" ? (@ == 6000)')
       AND NOT jsonb_path_exists(plan, '$.**."Scope Fallback"') AS large_group_scope_scan_plan_ok,
       pg_temp.same('SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 99 AND f.amount > 10') AS large_group_scope_scan_parity
FROM p;

WITH p AS (
	SELECT pg_temp.plan_of('SELECT count(*), sum(f.amount) FROM facts f JOIN entities e ON e.entity_id = f.entity_id WHERE e.tier = 2 AND f.amount > 10') AS plan
)
SELECT jsonb_path_exists(plan, '$.**."Custom Plan Provider" ? (@ == "Sift Aggregate")')
       AND jsonb_path_exists(plan, '$.**."Join Key Filters" ? (@ >= 1)')
       AND jsonb_path_exists(plan, '$.**."Lookup Rows Loaded" ? (@ == 6880)') AS large_join_pushdown_hash_plan_ok,
       pg_temp.same('SELECT count(*), sum(f.amount) FROM facts f JOIN entities e ON e.entity_id = f.entity_id WHERE e.tier = 2 AND f.amount > 10') AS large_join_pushdown_hash_parity
FROM p;

WITH p AS (
	SELECT pg_temp.plan_of('SELECT count(*), sum(f.amount) FROM facts f WHERE EXISTS (SELECT 1 FROM entities_nonuniq e WHERE e.entity_id = f.entity_id AND e.tier = 2) AND f.amount > 10') AS plan
)
SELECT jsonb_path_exists(plan, '$.**."Custom Plan Provider" ? (@ == "Sift Join Key Aggregate")')
       AND jsonb_path_exists(plan, '$.**."Join Key Filter" ? (@ == "Pushed into source scan")')
       AND jsonb_path_exists(plan, '$.**."Join Key Values Pushed" ? (@ == 6880)') AS large_semi_join_key_agg_plan_ok,
       pg_temp.same('SELECT count(*), sum(f.amount) FROM facts f WHERE EXISTS (SELECT 1 FROM entities_nonuniq e WHERE e.entity_id = f.entity_id AND e.tier = 2) AND f.amount > 10') AS large_semi_join_key_agg_parity
FROM p;

-- Verify work_mem pre-check cleanly falls back when budget is tiny
SET work_mem = '64kB';
WITH p AS (
	SELECT pg_temp.plan_of('SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 99 AND f.amount > 10') AS plan
)
SELECT jsonb_path_exists(plan, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Scan")')
       AND jsonb_path_exists(plan, '$.**."Scope Source" ? (@ == "Join")')
       AND jsonb_path_exists(plan, '$.**."Scope Fallback" ? (@ like_regex "work_mem")') AS tiny_work_mem_fallback_plan_ok,
       pg_temp.same('SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 99 AND f.amount > 10') AS tiny_work_mem_fallback_parity
FROM p;
RESET work_mem;
DROP TABLE entities_nonuniq;

-- 8. Wide-span (>600 months) pair-edited member: unbounded falls back cleanly (exact parity); bounded clamps and uses Stored summary
INSERT INTO entity_groups VALUES (122, 1);
INSERT INTO facts VALUES
	(20002, 122, 1, 'web', true, TIMESTAMP '1960-01-15 10:00:00', NULL, 11, '{"k":1.0,"m":1.0,"n":1}'),
	(20003, 122, 1, 'web', true, TIMESTAMP '2025-06-15 10:00:00', NULL, 22, '{"k":2.0,"m":2.0,"n":2}');

SELECT label, ok FROM (VALUES
	('8a_wide_span_unbounded_month_parity',
	 pg_temp.same('SELECT date_trunc(''month'', f.event_date), count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 GROUP BY 1')),
	('8b_wide_span_unbounded_year_parity',
	 pg_temp.same('SELECT date_trunc(''year'', f.event_date), count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 GROUP BY 1')),
	('8c_wide_span_windowed_month_summary',
	 pg_temp.check_summary('SELECT date_trunc(''month'', f.event_date), count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date >= TIMESTAMP ''2024-01-01'' AND f.event_date < TIMESTAMP ''2026-02-01'' GROUP BY 1'))
) t(label, ok) ORDER BY label;

-- 9. Non-finite and max DATE bounds on event_date::date <= / > (const and prepared $1) must not error or mishandle -infinity/infinity
INSERT INTO facts VALUES
	(20004, 1, 1, 'web', true, TIMESTAMP '-infinity', NULL, 33, '{"k":1.0,"m":1.0,"n":1}'),
	(20005, 1, 1, 'web', true, TIMESTAMP 'infinity', NULL, 44, '{"k":1.0,"m":1.0,"n":1}');

SELECT label, pg_temp.same(q) AS ok FROM (VALUES
	('9a_max_date_le',
	 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date::date <= DATE ''5874897-12-31'''),
	('9b_max_date_gt',
	 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date::date > DATE ''5874897-12-31'''),
	('9c_neginf_date_le',
	 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date::date <= DATE ''-infinity'''),
	('9d_posinf_date_le',
	 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date::date <= DATE ''infinity'''),
	('9e_posinf_date_gt',
	 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date::date > DATE ''infinity''')
) t(label, q) ORDER BY label;

SET plan_cache_mode = force_generic_plan;
PREPARE p_date_le(date) AS
	SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date::date <= $1;
-- Direct generic EXECUTE parity for max DATE, -infinity, infinity, and normal DATE
DO $$
DECLARE
	d date;
	c1 bigint; s1 bigint; c2 bigint; s2 bigint;
BEGIN
	FOREACH d IN ARRAY ARRAY[DATE '5874897-12-31', DATE '-infinity', DATE 'infinity', DATE '2024-06-15'] LOOP
		SET LOCAL sift.enable_agg = on;
		EXECUTE 'EXECUTE p_date_le(' || quote_literal(d::text) || '::date)' INTO c1, s1;
		SET LOCAL sift.enable_agg = off;
		SELECT count(*), sum(f.amount) INTO c2, s2
		FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
		WHERE g.group_id = 1 AND f.event_date::date <= d;
		IF c1 IS DISTINCT FROM c2 OR s1 IS DISTINCT FROM s2 THEN
			RAISE EXCEPTION 'param date_le mismatch for %: (%,%) vs (%,%)', d, c1, s1, c2, s2;
		END IF;
	END LOOP;
END $$;
DEALLOCATE p_date_le;
RESET plan_cache_mode;

-- 10. KEY_EXISTS dim with SQL NULL jsonb documents: NOT (doc ? 'k') must NOT count rows where doc IS NULL (stored + L0 slab)
CREATE TABLE facts_jnull (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamp,
	amount int,
	metrics jsonb
) WITH (autovacuum_enabled = false);
INSERT INTO facts_jnull
SELECT i,
       1 + (i % 30),
       TIMESTAMP '2025-01-01' + ((i % 60) * interval '1 day'),
       i % 20,
       CASE WHEN i % 3 = 0 THEN NULL::jsonb
            WHEN i % 3 = 1 THEN '{}'::jsonb
            ELSE jsonb_build_object('k', 'v' || (i % 5)) END
FROM generate_series(1, 600) i;
CREATE INDEX facts_jnull_scope ON facts_jnull USING sift_col (id, entity_id, event_date, amount, metrics)
WITH (
	paths = 'metrics.k text',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
ANALYZE facts_jnull;

SELECT label, pg_temp.check_summary(q) AS ok FROM (VALUES
	('10a_jnull_stored_filter',
	 'SELECT count(*), count(*) FILTER (WHERE f.metrics ? ''k''), count(*) FILTER (WHERE NOT (f.metrics ? ''k'')), sum(f.amount) FILTER (WHERE NOT (f.metrics ? ''k'')) FROM facts_jnull f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1'),
	('10b_jnull_stored_where_not',
	 'SELECT count(*), sum(f.amount) FROM facts_jnull f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND NOT (f.metrics ? ''k'')'),
	('10c_jnull_stored_where_has',
	 'SELECT count(*), sum(f.amount) FROM facts_jnull f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.metrics ? ''k''')
) t(label, q) ORDER BY label;

-- Live L0 slab rows with NULL doc, empty doc, and key-present doc
INSERT INTO facts_jnull VALUES
	(1001, 1, TIMESTAMP '2025-03-01', 5, NULL),
	(1002, 1, TIMESTAMP '2025-03-02', 7, '{}'::jsonb),
	(1003, 1, TIMESTAMP '2025-03-03', 9, '{"k":"live"}'::jsonb);

SELECT label, pg_temp.check_summary(q) AS ok FROM (VALUES
	('10d_jnull_slab_filter',
	 'SELECT count(*), count(*) FILTER (WHERE f.metrics ? ''k''), count(*) FILTER (WHERE NOT (f.metrics ? ''k'')), sum(f.amount) FILTER (WHERE NOT (f.metrics ? ''k'')) FROM facts_jnull f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1'),
	('10e_jnull_slab_where_not',
	 'SELECT count(*), sum(f.amount) FROM facts_jnull f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND NOT (f.metrics ? ''k'')'),
	('10f_jnull_slab_where_has',
	 'SELECT count(*), sum(f.amount) FROM facts_jnull f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.metrics ? ''k''')
) t(label, q) ORDER BY label;

-- Confirm NULL jsonb documents exist and are strictly excluded from FILTER (WHERE NOT (metrics ? 'k'))
SELECT count(*) FILTER (WHERE f.metrics IS NULL) > 0 AS has_null_docs,
       count(*) FILTER (WHERE NOT (f.metrics ? 'k'))
           < count(*) - count(*) FILTER (WHERE f.metrics ? 'k') AS null_docs_excluded_from_not_exists
FROM facts_jnull f JOIN entity_groups g ON g.entity_id = f.entity_id
WHERE g.group_id = 1;

-- 11. Non-UTC timezone (America/New_York) parity for timestamptz::date and GROUP BY year|day (including DST boundaries)
CREATE TABLE facts_tz (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	amount int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts_tz
SELECT i,
       1 + (i % 30),
       TIMESTAMPTZ '2024-01-01 00:00:00+00' + ((i % 730) * interval '1 day') + ((i % 24) * interval '1 hour'),
       (i % 40) - 5
FROM generate_series(1, 2400) i;
CREATE INDEX facts_tz_scope ON facts_tz USING sift_col (id, entity_id, event_date, amount)
WITH (
	key_order = 'entity_id, event_date',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
ANALYZE facts_tz;

SET TimeZone = 'America/New_York';
SELECT label, pg_temp.check_summary(q) AS ok FROM (VALUES
	('11a_tz_cast_date_ge_le',
	 'SELECT count(*), sum(f.amount) FROM facts_tz f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date::date >= DATE ''2024-06-10'' AND f.event_date::date <= DATE ''2024-09-15'''),
	('11b_tz_cast_date_gt_lt',
	 'SELECT count(*), sum(f.amount) FROM facts_tz f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date::date > DATE ''2024-12-31'' AND f.event_date::date < DATE ''2025-03-10''')
) t(label, q) ORDER BY label;

SELECT label,
       jsonb_path_exists(pg_temp.plan_of(q), '$.**."Scope Fallback"') AND pg_temp.same(q) AS ok
FROM (VALUES
	('11c_tz_group_year',
	 'SELECT date_trunc(''year'', f.event_date), count(*), sum(f.amount) FROM facts_tz f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 GROUP BY 1'),
	('11d_tz_group_day_spring_dst',
	 'SELECT date_trunc(''day'', f.event_date), count(*), sum(f.amount) FROM facts_tz f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date >= TIMESTAMPTZ ''2025-03-08 00:00:00-05'' AND f.event_date < TIMESTAMPTZ ''2025-03-12 00:00:00-04'' GROUP BY 1'),
	('11e_tz_group_day_fall_dst_cast',
	 'SELECT date_trunc(''day'', f.event_date)::date, count(*), sum(f.amount) FROM facts_tz f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date >= TIMESTAMPTZ ''2024-11-02 00:00:00-04'' AND f.event_date < TIMESTAMPTZ ''2024-11-05 00:00:00-05'' GROUP BY 1')
) t(label, q) ORDER BY label;
SET TimeZone = 'UTC';

DROP TABLE facts_tz, facts_jnull;
DROP TABLE facts, dims, dims_nonuniq, entities, entity_groups;
