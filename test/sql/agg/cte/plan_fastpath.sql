\pset format unaligned
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.agg_force = off;

CREATE TABLE fastpath_facts (id int PRIMARY KEY, k int NOT NULL, amount int NOT NULL, divisor int NOT NULL);
INSERT INTO fastpath_facts SELECT i, i % 4, i % 9, 1 + i % 3 FROM generate_series(1, 256) i;
CREATE INDEX fastpath_col ON fastpath_facts USING sift_col (id, k, amount, divisor);
VACUUM (FREEZE, ANALYZE) fastpath_facts;

CREATE FUNCTION pg_temp.plan(q text, enabled bool) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE result jsonb;
BEGIN
  PERFORM set_config('sift.enable_agg', enabled::text, true);
  EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO result;
  RETURN result;
END $$;

CREATE FUNCTION pg_temp.result(q text, enabled bool) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  RETURN sift_helpers.answer(q, enabled);
EXCEPTION WHEN division_by_zero THEN
  RETURN SQLSTATE || ' ' || SQLERRM;
END $$;

SELECT $q$
WITH facts AS MATERIALIZED (SELECT k, amount FROM fastpath_facts),
rollups AS (
  SELECT k, sum(amount) AS total FROM facts GROUP BY k
  UNION ALL
  SELECT NULL::int, sum(amount) FROM facts
)
SELECT * FROM rollups
$q$ AS rollup \gset

SELECT pg_temp.plan(:'rollup', true) = pg_temp.plan(:'rollup', false) AS cost_fallback;
SET sift.agg_force = on;
SELECT pg_temp.plan(:'rollup', true)::text LIKE '%Sift Aggregate%' AS uses_index,
       pg_temp.plan(:'rollup', true) = pg_temp.plan(:'rollup', true) AS same_plan_and_cost,
       pg_temp.result(:'rollup', true) = pg_temp.result(:'rollup', false) AS same_rows;

SELECT $q$
WITH facts AS MATERIALIZED (SELECT 20 / divisor AS amount FROM fastpath_facts),
rollups AS (
  SELECT sum(amount) AS total FROM facts
  UNION ALL
  SELECT max(amount)::bigint FROM facts
)
SELECT * FROM rollups WHERE total > 0
$q$ AS checked \gset
SELECT pg_temp.plan(:'checked', true)::text NOT LIKE '%CTE Scan%' AS filtered_readers_inline,
       pg_temp.result(:'checked', true) = pg_temp.result(:'checked', false) AS same_reader_rows;
UPDATE fastpath_facts SET divisor = 0 WHERE id = 1;
SELECT pg_temp.result(:'checked', true) AS sift_error,
       pg_temp.result(:'checked', false) AS postgres_error;

SELECT $q$SELECT DISTINCT k, first_value(amount) OVER (PARTITION BY k ORDER BY id) FROM fastpath_facts$q$ AS windowed \gset
SELECT pg_temp.plan(:'windowed', true)::text LIKE '%Sift Distinct On%' AS window_rewritten,
       pg_temp.result(:'windowed', true) = pg_temp.result(:'windowed', false) AS window_rows;

CREATE ROLE fastpath_reader;
GRANT SELECT ON fastpath_facts TO fastpath_reader;
ALTER TABLE fastpath_facts ENABLE ROW LEVEL SECURITY;
CREATE POLICY visible ON fastpath_facts USING (k > 0);
SET ROLE fastpath_reader;
SELECT pg_temp.plan(:'rollup', true) = pg_temp.plan(:'rollup', false) AS rls_plan,
       pg_temp.result(:'rollup', true) = pg_temp.result(:'rollup', false) AS rls_rows;
RESET ROLE;
ALTER TABLE fastpath_facts DISABLE ROW LEVEL SECURITY;

DROP INDEX fastpath_col;
SELECT pg_temp.plan(:'rollup', true) = pg_temp.plan(:'rollup', false) AS plan_without_index;
CREATE INDEX fastpath_new_col ON fastpath_facts USING sift_col (k, amount);
VACUUM (FREEZE, ANALYZE) fastpath_facts;
SELECT sift_helpers.agg_index_used(:'rollup') = 'Index: fastpath_new_col' AS uses_new_index;

DROP TABLE fastpath_facts;
DROP ROLE fastpath_reader;
DROP EXTENSION pg_sift_helpers;
RESET sift.agg_force;
RESET sift.enable_agg;
RESET max_parallel_workers_per_gather;
RESET jit;
RESET client_min_messages;
