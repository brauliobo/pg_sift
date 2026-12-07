-- Safe hashed SubPlan in GROUP BY key (pre-join derivation and post-join expression) with star-join,
-- CROSS JOIN LATERAL jsonb_each(...), VALUES CTE daterange, and IN (SELECT ...) semi-join, plus
-- raising SubPlan error parity beside INNER and SEMI joins.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;

CREATE SCHEMA ssp_gk;
SET search_path = ssp_gk, public;

\ir test/common/sql/agg/base.sql

CREATE FUNCTION is_sift_agg(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE line text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF line LIKE '%Custom Scan (Sift Aggregate)%' THEN
			RETURN true;
		END IF;
	END LOOP;
	RETURN false;
END $$;

CREATE TABLE dims (id int PRIMARY KEY, kind text, weight float8);
INSERT INTO dims SELECT g, 'k' || (g % 5), (g % 10) + 1.0 FROM generate_series(1, 30) g;

CREATE TABLE lookup_tbl (id int);
INSERT INTO lookup_tbl SELECT g FROM generate_series(1, 200) g WHERE g % 2 = 0;

CREATE TABLE lookup_kind (kind text);
INSERT INTO lookup_kind VALUES ('k0'), ('k2'), ('k4');

CREATE TABLE semi_tbl (id int, active bool);
INSERT INTO semi_tbl SELECT g, (g % 3 <> 0) FROM generate_series(1, 25) g;

CREATE TABLE facts_c (id int, dim_id int, event_date date, metrics jsonb);
INSERT INTO facts_c
SELECT i, 1 + (i % 30), date '2026-01-01' + (i % 45),
       jsonb_build_object('a', (i % 10)::float8, 'b', (i % 7)::float8)
FROM generate_series(1, 2000) i;
CREATE INDEX facts_c_col ON facts_c USING sift_col (id, dim_id, event_date, metrics)
  WITH (paths = 'metrics.* float8');

CREATE TABLE facts_t (id int, dim_id int, event_date date, metrics jsonb) USING sift_table;
SELECT sift.table_set_paths('facts_t', 'metrics', 'metrics.* float8') IS NOT NULL AS set_paths;
INSERT INTO facts_t SELECT * FROM facts_c;

VACUUM (FREEZE, ANALYZE) facts_c, facts_t, dims, lookup_tbl, lookup_kind, semi_tbl;

-- 1. Safe hashed SubPlan in GROUP BY key (both pre-join SVD_PG_EXPR and post-join jexpr)
--    with INNER star-join, CROSS JOIN LATERAL jsonb_each, VALUES CTE daterange, and IN semi-join.
SELECT t,
       v.label,
       is_sift_agg(format(v.q, t)) AS sift_agg,
       outcome(format(v.q, t), false) = outcome(format(v.q, t), true) AS parity
FROM unnest(ARRAY['facts_c', 'facts_t']) AS t,
(VALUES
 ('pre-join SubPlan GROUP BY key + lateral jsonb_each + VALUES daterange + semi-join',
  $q$WITH spans(period, span) AS (VALUES ('jan', daterange('2026-01-01', '2026-02-01', '[)')), ('feb', daterange('2026-02-01', '2026-03-01', '[)')))
     SELECT s.period,
            kv.key,
            (f.dim_id IN (SELECT id FROM lookup_tbl)) AS in_lookup,
            d.kind,
            count(*) AS n,
            sum((kv.value #>> '{}')::float8) AS total
     FROM %I f
     JOIN dims d ON d.id = f.dim_id
     CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
     JOIN spans s ON f.event_date <@ s.span
     WHERE f.dim_id IN (SELECT id FROM semi_tbl WHERE active)
     GROUP BY 1, 2, 3, 4$q$),
 ('post-join dim SubPlan GROUP BY key + lateral jsonb_each + VALUES daterange + semi-join',
  $q$WITH spans(period, span) AS (VALUES ('jan', daterange('2026-01-01', '2026-02-01', '[)')), ('feb', daterange('2026-02-01', '2026-03-01', '[)')))
     SELECT s.period,
            kv.key,
            (d.kind IN (SELECT kind FROM lookup_kind)) AS kind_hit,
            count(*) AS n,
            sum((kv.value #>> '{}')::float8) AS total
     FROM %I f
     JOIN dims d ON d.id = f.dim_id
     CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
     JOIN spans s ON f.event_date <@ s.span
     WHERE f.dim_id IN (SELECT id FROM semi_tbl WHERE active)
     GROUP BY 1, 2, 3$q$),
 ('pre-join + post-join SubPlans + semi-join',
  $q$SELECT (f.dim_id IN (SELECT id FROM lookup_tbl)) AS f_hit,
            (d.kind IN (SELECT kind FROM lookup_kind)) AS d_hit,
            count(*) AS n,
            sum(d.weight) AS sw
     FROM %I f
     JOIN dims d ON d.id = f.dim_id
     WHERE f.dim_id IN (SELECT id FROM semi_tbl WHERE active)
     GROUP BY 1, 2$q$),
 ('nested materialized CTE inside subquery SubPlan',
  $q$WITH outer_c AS MATERIALIZED (SELECT 1 AS id)
     SELECT * FROM (
       WITH inner_c AS MATERIALIZED (SELECT id FROM lookup_tbl)
       SELECT (f.dim_id IN (SELECT id FROM inner_c)) AS hit, count(*) AS n
       FROM %I f
       JOIN dims d ON d.id = f.dim_id
       WHERE f.dim_id IN (SELECT id FROM semi_tbl WHERE active)
       GROUP BY 1
     ) sub
     ORDER BY 1$q$)
) AS v(label, q)
ORDER BY t, v.label;

-- F1 coverage when testing GUC sift.test_create_format1 is available (identical output on release build)
CREATE FUNCTION check_f1_star_subplan() RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	has_f1 bool := current_setting('sift.test_create_format1', true) IS NOT NULL;
	q text;
	ok bool := true;
BEGIN
	IF NOT has_f1 THEN
		RETURN true;
	END IF;
	PERFORM set_config('sift.test_create_format1', 'on', true);
	CREATE TABLE facts_c1 (LIKE facts_c);
	INSERT INTO facts_c1 SELECT * FROM facts_c;
	CREATE INDEX facts_c1_col ON facts_c1 USING sift_col (id, dim_id, event_date, metrics)
	  WITH (paths = 'metrics.* float8');
	CREATE TABLE facts_t1 (LIKE facts_c) USING sift_table;
	PERFORM sift.table_set_paths('facts_t1', 'metrics', 'metrics.* float8');
	INSERT INTO facts_t1 SELECT * FROM facts_c;
	PERFORM set_config('sift.test_create_format1', 'off', true);
	ANALYZE facts_c1, facts_t1;
	FOR q IN VALUES
	  ($q$WITH spans(period, span) AS (VALUES ('jan', daterange('2026-01-01', '2026-02-01', '[)')), ('feb', daterange('2026-02-01', '2026-03-01', '[)')))
	      SELECT s.period, kv.key, (f.dim_id IN (SELECT id FROM lookup_tbl)) AS in_lookup, count(*)
	      FROM facts_c1 f JOIN dims d ON d.id = f.dim_id
	      CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
	      JOIN spans s ON f.event_date <@ s.span
	      WHERE f.dim_id IN (SELECT id FROM semi_tbl WHERE active) GROUP BY 1, 2, 3$q$),
	  ($q$WITH spans(period, span) AS (VALUES ('jan', daterange('2026-01-01', '2026-02-01', '[)')), ('feb', daterange('2026-02-01', '2026-03-01', '[)')))
	      SELECT s.period, kv.key, (f.dim_id IN (SELECT id FROM lookup_tbl)) AS in_lookup, count(*)
	      FROM facts_t1 f JOIN dims d ON d.id = f.dim_id
	      CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
	      JOIN spans s ON f.event_date <@ s.span
	      WHERE f.dim_id IN (SELECT id FROM semi_tbl WHERE active) GROUP BY 1, 2, 3$q$)
	LOOP
		ok := ok AND is_sift_agg(q) AND (outcome(q, false) = outcome(q, true));
	END LOOP;
	DROP TABLE facts_c1, facts_t1;
	RETURN ok;
END $$;
SELECT check_f1_star_subplan() AS f1_ok;

-- 2. Raising SubPlan in GROUP BY key beside INNER / SEMI join: exact error parity with PostgreSQL
SELECT t,
       v.label,
       outcome(format(v.q, t), false) = outcome(format(v.q, t), true) AS parity,
       left(outcome(format(v.q, t), true), 30) AS err
FROM unnest(ARRAY['facts_c', 'facts_t']) AS t,
(VALUES
 ('raising subquery inside IN SubPlan in GROUP BY beside INNER + SEMI join',
  $q$SELECT (f.dim_id IN (SELECT 1 / (id - 10) FROM lookup_tbl)) AS hit, count(*)
     FROM %I f
     JOIN dims d ON d.id = f.dim_id
     WHERE f.dim_id IN (SELECT id FROM semi_tbl WHERE active)
     GROUP BY 1$q$),
 ('raising LHS of IN SubPlan in GROUP BY beside INNER + SEMI join',
  $q$SELECT ((1 / (f.dim_id - 10)) IN (SELECT id FROM lookup_tbl)) AS hit, count(*)
     FROM %I f
     JOIN dims d ON d.id = f.dim_id
     WHERE f.dim_id IN (SELECT id FROM semi_tbl WHERE active)
     GROUP BY 1$q$),
 ('raising post-join ON beside safe SubPlan in GROUP BY',
  $q$SELECT (f.dim_id IN (SELECT id FROM lookup_tbl)) AS hit, count(*)
     FROM %I f
     JOIN dims d ON d.id = f.dim_id AND d.weight < 100.0 / (f.dim_id - 10)
     WHERE f.dim_id IN (SELECT id FROM semi_tbl WHERE active)
     GROUP BY 1$q$)
) AS v(label, q)
ORDER BY t, v.label;

SET client_min_messages = warning;
DROP SCHEMA ssp_gk CASCADE;
RESET ALL;
