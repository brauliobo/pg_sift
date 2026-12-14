-- Regression test for exponential O(2^K) explosion in sift_cte_readers_raise_alike on diamond NOT MATERIALIZED CTEs.
-- Proves bounded planning overhead across diamond CTE chains (4N vs N bounded, no hang) and exact PG result parity,
-- including when the cte_read_steps limit is hit.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE d_ev (id int PRIMARY KEY, g int NOT NULL, x int NOT NULL);
INSERT INTO d_ev SELECT i, i % 5, 1 + (i % 7) FROM generate_series(1, 200) i;
CREATE INDEX d_ev_col ON d_ev USING sift_col (id, g, x);
VACUUM (FREEZE, ANALYZE) d_ev;

-- Build a K-level diamond NOT MATERIALIZED CTE chain over a shared base CTE (each level references previous twice via UNION ALL)
CREATE FUNCTION diamond_union_q(k int, aggregate_readers bool DEFAULT true) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	reader text := CASE WHEN aggregate_readers THEN 'SELECT g, sum(v) AS v FROM base GROUP BY g' ELSE 'SELECT g, v FROM base' END;
	parts text[] := ARRAY[
		'base AS MATERIALIZED (SELECT g, 100 / x AS v FROM d_ev)',
		format('c1 AS NOT MATERIALIZED (%s UNION ALL %s)', reader, reader)
	];
	i int;
BEGIN
	FOR i IN 2..k LOOP
		parts := array_append(parts, format('c%s AS NOT MATERIALIZED (SELECT g, v FROM c%s UNION ALL SELECT g, v FROM c%s)', i, i - 1, i - 1));
	END LOOP;
	RETURN format('WITH %s SELECT g, sum(v) AS sv, count(*) AS n FROM c%s GROUP BY g ORDER BY g', array_to_string(parts, ', '), k);
END $$;

-- Build a K-level diamond NOT MATERIALIZED CTE chain via JOIN
CREATE FUNCTION diamond_join_q(k int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	parts text[] := ARRAY['base AS MATERIALIZED (SELECT id, g, 100 / x AS v FROM d_ev)'];
	i int;
BEGIN
	FOR i IN 1..k LOOP
		IF i = 1 THEN
			parts := array_append(parts, 'c1 AS NOT MATERIALIZED (SELECT a.id, a.g, a.v FROM base a JOIN base b ON a.id = b.id)');
		ELSE
			parts := array_append(parts, format('c%s AS NOT MATERIALIZED (SELECT a.id, a.g, a.v FROM c%s a JOIN c%s b ON a.id = b.id)', i, i - 1, i - 1));
		END IF;
	END LOOP;
	RETURN format('WITH %s SELECT g, sum(v) AS sv, count(*) AS n FROM c%s GROUP BY g ORDER BY g', array_to_string(parts, ', '), k);
END $$;

-- Measure backend CPU time so scheduler delays do not count as planning work.
CREATE FUNCTION pg_temp.backend_cpu_ms() RETURNS float8
AS 'pg_sift', 'sift_test_cte_cpu_ms' LANGUAGE C;

CREATE FUNCTION plan_ms(q text, enabled bool) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE
	t0 float8;
	l text;
BEGIN
	PERFORM set_config('sift.enable_agg', enabled::text, true);
	t0 := pg_temp.backend_cpu_ms();
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		NULL;
	END LOOP;
	RETURN pg_temp.backend_cpu_ms() - t0;
END $$;

CREATE FUNCTION outcome(q text, enabled bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.enable_agg', enabled::text, true);
	EXECUTE format('SELECT coalesce(string_agg(x::text, ''|'' ORDER BY x::text), ''<empty>'') FROM (%s) x', q) INTO r;
	RETURN r;
EXCEPTION WHEN OTHERS THEN
	RETURN SQLSTATE || ' ' || SQLERRM;
END $$;

-- Warm up planner
SELECT plan_ms(diamond_union_q(4, false), true) > 0 AS warmed_u, plan_ms(diamond_join_q(4), true) > 0 AS warmed_j;

-- 1. Planning with sift enabled stays fast (< 2000ms) and bounded vs PG standard_planner (not O(2^K) subxact explosion)
SELECT
	u_on < 2000.0 AS union_8_fast,
	(u_on / GREATEST(u_off, 1.0)) < 10.0 AS union_8_bounded,
	(u_6 / GREATEST(u_2, 1.0)) < 50.0 AS union_3n_bounded,
	j_on < GREATEST(2000.0, j_off * 2.0) AS join_6_fast,
	(j_on / GREATEST(j_off, 1.0)) < 10.0 AS join_6_bounded
FROM (
	SELECT plan_ms(diamond_union_q(8, false), true) AS u_on,
	       plan_ms(diamond_union_q(8, false), false) AS u_off,
	       plan_ms(diamond_union_q(6, false), true) AS u_6,
	       plan_ms(diamond_union_q(2, false), true) AS u_2,
	       plan_ms(diamond_join_q(6), true) AS j_on,
	       plan_ms(diamond_join_q(6), false) AS j_off
) t;

-- Aggregate readers expose the copy limit by making Sift scans eligible.
SET sift.agg_force = on;
\pset format unaligned
WITH cases(label, q, shared, scan_limit) AS (
	VALUES ('32 copies', diamond_union_q(5), false, 32),
	       ('64 copies', diamond_union_q(6), true, 1),
	       ('64 copies with c5 materialized',
	        replace(diamond_union_q(6), 'c5 AS NOT MATERIALIZED', 'c5 AS MATERIALIZED'), false, 32)
), plans AS (
	SELECT label, shared, scan_limit, sift_helpers.plan_text(q) AS plan FROM cases
)
SELECT label,
       (plan ~ 'CTE Scan on base\M') = shared AS expected_shared,
       (regexp_count(plan, 'Scan[^\n]* on d_ev\M|Index: d_ev_col\M') + COALESCE((regexp_match(plan, 'Input Aggregate Count: ([0-9]+)'))[1]::int, 0)) BETWEEN 1 AND scan_limit AS bounded_scans
FROM plans ORDER BY label;

-- Base has one direct reader and one reader inside a MATERIALIZED passthrough.
WITH cases(repeated, readers, shared) AS (
	VALUES ('passthrough', 31, false), ('passthrough', 32, true),
	       ('tail', 30, false), ('tail', 31, true)
), queries AS (
	SELECT repeated, readers, shared,
	       'WITH base AS MATERIALIZED (SELECT g, x AS v FROM d_ev),
	             passthrough AS MATERIALIZED (SELECT g, v FROM base)' ||
	       CASE WHEN repeated = 'tail' THEN ', tail AS MATERIALIZED (SELECT g, v FROM passthrough)' ELSE '' END ||
	       ' SELECT g, sum(v) FROM base GROUP BY g UNION ALL ' ||
	       CASE WHEN repeated = 'tail' THEN 'SELECT g, sum(v) FROM passthrough GROUP BY g UNION ALL ' ELSE '' END ||
	       string_agg(format('SELECT g, sum(v) FROM %I GROUP BY g', repeated), ' UNION ALL ') AS q
	FROM cases CROSS JOIN LATERAL generate_series(1, readers)
	GROUP BY repeated, readers, shared
), plans AS (
	SELECT repeated, readers, shared, sift_helpers.plan_text(q) AS plan FROM queries
)
SELECT repeated, readers,
       plan !~ 'CTE Scan on base\M' AS base_inlined,
       (plan ~ ('CTE Scan on ' || repeated || '\M')) = shared AS expected_shared,
       regexp_count(plan, 'Scan[^\n]* on d_ev\M|Index: d_ev_col\M') AS fact_scans
FROM plans ORDER BY repeated, readers;
\pset format aligned
RESET sift.agg_force;
-- 2. Exact PG result parity on diamond CTEs (clean rows)
SELECT
	outcome(diamond_join_q(6), true) = outcome(diamond_join_q(6), false) AS join_6_parity,
	outcome(diamond_union_q(6, false), true) = outcome(diamond_union_q(6, false), false) AS union_6_parity;

-- 3. Step cap (cte_read_steps lowered via sift.test_limits) falls back cleanly with exact PG result parity
SET sift.test_limits = 'cte_read_steps=4';
SELECT
	outcome(diamond_join_q(6), true) = outcome(diamond_join_q(6), false) AS capped_join_parity,
	outcome(diamond_union_q(6, false), true) = outcome(diamond_union_q(6, false), false) AS capped_union_parity;
RESET sift.test_limits;

-- 4. Raising row parity on diamond CTE
INSERT INTO d_ev VALUES (999, 1, 0);
SELECT
	outcome(diamond_join_q(6), true) = outcome(diamond_join_q(6), false) AS raise_join_parity,
	outcome(diamond_union_q(6, false), true) = outcome(diamond_union_q(6, false), false) AS raise_union_parity;

DROP FUNCTION outcome(text, bool), plan_ms(text, bool), diamond_join_q(int), diamond_union_q(int, bool);
DROP TABLE d_ev;
DROP EXTENSION pg_sift_helpers, pg_sift_test, pg_sift;
