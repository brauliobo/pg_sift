\pset format unaligned
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.agg_force = on;
SET enable_hashagg = off;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_nestloop = off;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexscan = off;

CREATE TABLE dci_dim (id int PRIMARY KEY, a int);
INSERT INTO dci_dim SELECT i, i % 7 FROM generate_series(1, 200) i;
CREATE TABLE dci_fact (id int PRIMARY KEY, dim_id int, v int);
INSERT INTO dci_fact SELECT i, 1 + i % 200, i % 11 FROM generate_series(1, 3000) i;
CREATE INDEX dci_dim_journal ON dci_dim USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dci_fact_col ON dci_fact USING sift_col (id, dim_id, v) WITH (connect = 'dim_id -> dci_dim(id)');
VACUUM (FREEZE, ANALYZE) dci_dim, dci_fact;

-- OFFSET 0 keeps the function call in the cached dimension expression.
CREATE FUNCTION dci_key(int) RETURNS int IMMUTABLE STRICT LANGUAGE sql AS $$ SELECT $1 % 2 OFFSET 0 $$;

CREATE FUNCTION pg_temp.dci_check(want_hit bool, want_sum bigint) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
  q constant text := 'SELECT d.a, sum(f.v) AS total FROM dci_fact f JOIN dci_dim d ON d.id = f.dim_id
                      WHERE dci_key(d.id) = 0 GROUP BY d.a';
  rows constant text := 'SELECT array_agg(q::text ORDER BY a), sum(total) FROM (' || q || ') q';
  plan jsonb;
  cache text;
  got text[];
  expected text[];
  total bigint;
BEGIN
  SET LOCAL sift.enable_agg = on;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
  cache := jsonb_path_query_first(plan, '$.**."Lookup Cache"') #>> '{}';
  EXECUTE rows INTO got, total;
  SET LOCAL sift.enable_agg = off;
  EXECUTE rows INTO expected;
  RETURN cache = CASE WHEN want_hit THEN '1 hit, 0 built' ELSE '0 hit, 1 built' END
    AND got = expected AND total = want_sum;
END $$;

SELECT pg_temp.dci_check(false, 7496) AS built;
SELECT pg_temp.dci_check(true, 7496) AS reused;
CREATE OR REPLACE FUNCTION dci_key(int) RETURNS int IMMUTABLE STRICT LANGUAGE sql AS $$ SELECT $1 % 3 OFFSET 0 $$;
SELECT pg_temp.dci_check(false, 4950) AS rebuilt;
SELECT pg_temp.dci_check(true, 4950) AS reused;

DROP FUNCTION dci_key(int);
DROP TABLE dci_fact, dci_dim;
