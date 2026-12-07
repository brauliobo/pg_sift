\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
\ir test/common/sql/agg/base.sql
SET jit = off;
SET max_parallel_maintenance_workers = 0;
SET min_parallel_table_scan_size = 0;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 50;
SET cpu_tuple_cost = 1;
SET seq_page_cost = 20;
SET random_page_cost = 80;
SET enable_parallel_hash = off;
SET enable_nestloop = off;
SET enable_mergejoin = off;
SET parallel_leader_participation = off;
SET synchronize_seqscans = off;
SET plan_cache_mode = force_generic_plan;

CREATE TABLE rating_members (id int PRIMARY KEY) WITH (parallel_workers = 0, autovacuum_enabled = false);
INSERT INTO rating_members VALUES (1);
CREATE TABLE rating_facts (id int, member_id int, day date, metrics jsonb, padding text STORAGE PLAIN)
WITH (parallel_workers = 2, autovacuum_enabled = false);
INSERT INTO rating_facts
SELECT i, i, date '2025-01-01', jsonb_build_object('overall', 10, 'other', 3), repeat('x', 5000)
FROM generate_series(1, 702) i;
CREATE INDEX rating_facts_sift ON rating_facts USING sift_col (id, member_id, day, metrics)
WITH (key_order = 'member_id, day', paths = 'metrics.* float8');
ANALYZE rating_facts, rating_members;

SELECT $q$
  SELECT p.period, e.key, count(*)
  FROM rating_facts f
  JOIN rating_members m ON m.id = f.member_id
  JOIN (VALUES ('cur', daterange('2025-01-01', '2026-01-01')),
               ('prev', daterange('2024-01-01', '2025-01-01'))) p(period, days) ON f.day <@ p.days
  CROSS JOIN LATERAL jsonb_each(f.metrics) e
  WHERE CAST((f.metrics ->> 'overall') AS float) = 10
  GROUP BY 1, 2
$q$ AS q \gset

CREATE FUNCTION pg_temp.plan_source(statement text, do_analyze bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
  EXECUTE format('EXPLAIN (ANALYZE %s, FORMAT JSON) EXECUTE %I', CASE WHEN do_analyze THEN 'true' ELSE 'false' END, statement) INTO j;
  RETURN CASE WHEN jsonb_path_exists(j, 'lax $.**."Aggregate Source" ? (@ == "PostgreSQL")') THEN 'PostgreSQL fallback'
              WHEN jsonb_path_exists(j, 'lax $.**."Custom Plan Provider" ? (@ == "Sift Aggregate")') THEN 'Sift Aggregate'
              WHEN jsonb_path_exists(j, 'lax $.** ? (@."Node Type" == "Gather" && @.Plans[0]."Node Type" == "Hash Join"
                 && @.Plans[0]."Parallel Aware" == false && @.Plans[0].Plans[0]."Relation Name" == "rating_facts"
                 && @.Plans[0].Plans[0]."Parallel Aware" == true)') THEN 'PostgreSQL parallel hash'
              ELSE 'PostgreSQL plan' END;
EXCEPTION WHEN OTHERS THEN RETURN 'ERR ' || SQLSTATE || ' ' || SQLERRM;
END $$;

CREATE FUNCTION pg_temp.rating_rows(statement text) RETURNS TABLE (period text, key text, n bigint) LANGUAGE plpgsql AS $$
BEGIN
  RETURN QUERY EXECUTE format('EXECUTE %I', statement);
END $$;

SET max_parallel_workers_per_gather = 0;
PREPARE ratings_serial AS :q;
SELECT pg_temp.plan_source('ratings_serial', false);

SET max_parallel_workers_per_gather = 2;
SET sift.enable_agg = off;
PREPARE ratings_native AS :q;
SELECT pg_temp.plan_source('ratings_native', false);
SET sift.enable_agg = on;
PREPARE ratings_parallel AS :q;
SELECT pg_temp.plan_source('ratings_parallel', false), pg_temp.plan_source('ratings_parallel', true);
SELECT * FROM pg_temp.rating_rows('ratings_parallel') ORDER BY period, key;
SELECT runq(:'q', false) = runq(:'q', true) AS clean_parity;

DELETE FROM rating_members;
SELECT pg_temp.plan_source('ratings_parallel', true);
SELECT * FROM pg_temp.rating_rows('ratings_parallel') ORDER BY period, key;

INSERT INTO rating_facts VALUES (703, 1, date '2025-01-01', '{"overall":"10"}', '');
SELECT pg_temp.plan_source('ratings_parallel', true);
INSERT INTO rating_members VALUES (1);
SELECT * FROM pg_temp.rating_rows('ratings_parallel') ORDER BY period, key;
DELETE FROM rating_members;

UPDATE rating_facts SET metrics = '{"overall":"bad"}' WHERE id <> 1;
SET max_parallel_workers_per_gather = 0;
SELECT pg_temp.plan_source('ratings_serial', true), runq(:'q', false) AS postgres;

DELETE FROM rating_facts WHERE id = 1;
INSERT INTO rating_facts VALUES (704, 1, date '2025-01-01', '{"overall":"bad"}', '');
SET max_parallel_workers_per_gather = 2;
SELECT left(pg_temp.plan_source('ratings_native', true), 9) AS postgres,
       pg_temp.plan_source('ratings_parallel', true) = pg_temp.plan_source('ratings_native', true) AS exact_error;
INSERT INTO rating_members VALUES (1);
SELECT left(pg_temp.plan_source('ratings_native', true), 9) AS postgres,
       pg_temp.plan_source('ratings_parallel', true) = pg_temp.plan_source('ratings_native', true) AS exact_error;

REINDEX INDEX rating_facts_sift;
SELECT pushed(:'q') AS dirty_path_pushed;

DEALLOCATE ratings_native;
DEALLOCATE ratings_serial;
DEALLOCATE ratings_parallel;
DROP TABLE rating_facts, rating_members;
DROP FUNCTION outcome(text, bool), runs_in_scan(text), runq(text, bool), pushed(text);
DROP EXTENSION pg_sift;
