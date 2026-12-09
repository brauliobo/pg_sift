\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE memo_facts (id int, bucket int, amount int);
INSERT INTO memo_facts SELECT i, i % 4, i % 11 FROM generate_series(1, 12000) i;
VACUUM (FREEZE, ANALYZE) memo_facts;
CREATE INDEX memo_base ON memo_facts USING sift_col (id, bucket, amount) WITH (preagg = 'off');
CREATE INDEX memo_summary ON memo_facts USING sift_preagg (bucket) INCLUDE (amount) WITH (granularity = 'global');
CREATE FUNCTION pg_temp.header_reads() RETURNS bigint
AS '$libdir/pg_sift', 'sift_test_derived_cost_header_reads' LANGUAGE C STRICT;
CREATE FUNCTION pg_temp.planned_with_one_header(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  before bigint := pg_temp.header_reads();
  p jsonb;
BEGIN
  EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, FORMAT JSON) ' || q INTO p;
  RETURN pg_temp.header_reads() - before = 1 AND jsonb_path_exists(p, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
END $$;
SELECT 'shared costing header', pg_temp.planned_with_one_header($q$
WITH low AS MATERIALIZED (SELECT bucket, sum(amount) FROM memo_facts GROUP BY bucket),
     high AS MATERIALIZED (SELECT bucket, max(amount) FROM memo_facts GROUP BY bucket)
SELECT * FROM low UNION ALL SELECT * FROM high$q$);
PREPARE memo_plan AS SELECT sum(amount) FROM memo_facts;
EXECUTE memo_plan;
DROP INDEX memo_summary;
EXECUTE memo_plan;
DEALLOCATE memo_plan;
DROP TABLE memo_facts;
DROP EXTENSION pg_sift;
