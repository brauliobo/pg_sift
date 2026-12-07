CREATE EXTENSION pg_sift_helpers;
BEGIN;
SET LOCAL client_min_messages = warning;
SET LOCAL sift.agg_force = on;
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL enable_seqscan = off;

CREATE TEMP TABLE facts (id int NOT NULL, entity_id int NOT NULL);
INSERT INTO facts SELECT g, 1 + g % 20 FROM generate_series(1, 2005) g;
CREATE INDEX facts_sift ON facts USING sift_col (id, entity_id) WITH (key_order = 'entity_id, id');
CREATE TEMP TABLE entities (id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO entities SELECT g, CASE WHEN g % 2 = 0 THEN 'even' ELSE 'odd' END FROM generate_series(1, 20) g;
ANALYZE facts, entities;

CREATE FUNCTION pg_temp.plan(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE p jsonb;
BEGIN
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q INTO p;
  RETURN p->0->'Plan';
END
$$;

SELECT $q$
(SELECT d.kind, count(*) AS n FROM facts f JOIN (
  SELECT kg.entity_id, lm.kind
  FROM (SELECT DISTINCT entity_id FROM facts) kg
  CROSS JOIN LATERAL (SELECT kind FROM entities lm WHERE lm.id = kg.entity_id LIMIT 1) lm
  OFFSET 0
) d ON d.entity_id = f.entity_id
GROUP BY d.kind ORDER BY n DESC LIMIT 2)
UNION ALL SELECT set_config('application_name', 'after lookup', true), 0::bigint
UNION ALL SELECT entity_id::text, count(*) FROM facts GROUP BY entity_id
$q$ AS topn_query \gset

\pset format unaligned
WITH scans AS (
  SELECT jsonb_path_query(pg_temp.plan(:'topn_query'), 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")') AS node
)
SELECT count(*) AS sift_aggregates,
       count(*) FILTER (WHERE node ? 'Groups Dropped By Top-N') AS topn_aggregates,
       coalesce(max((node->>'Aggregates Sharing Scan')::int), 0) AS shared,
       sift_helpers.agg_fuse_agrees(:'topn_query') AS parity
FROM scans;

-- Keep the CTE producer in the plan while still planning each aggregate with Sift.
SET LOCAL sift.test_limits = 'cte_read_steps=1';
SELECT $q$
WITH cte AS MATERIALIZED (SELECT entity_id, count(DISTINCT id) AS n FROM facts GROUP BY entity_id)
SELECT 1 AS arm, c.n, count(f.id) FROM facts f JOIN cte c ON c.entity_id = f.entity_id GROUP BY 1, 2
UNION ALL
SELECT 2 AS arm, c.n, count(f.id) FROM facts f JOIN cte c ON c.entity_id = f.entity_id WHERE f.id < 1000 GROUP BY 1, 2
$q$ AS cte_query \gset

WITH scans AS (
  SELECT jsonb_path_query(pg_temp.plan(:'cte_query'), 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")') AS node
)
SELECT count(*) FILTER (WHERE node->>'Subplan Name' = 'CTE cte') AS cte_producers,
       max((node->>'Actual Loops')::int) FILTER (WHERE node->>'Subplan Name' = 'CTE cte') AS cte_loops,
       count(*) FILTER (WHERE node->>'Subplan Name' = 'CTE cte' AND node ? 'Aggregates Sharing Scan') AS cte_fused,
       count(*) FILTER (WHERE node->>'Parent Relationship' = 'Member' AND node->>'Aggregates Sharing Scan' = '2') AS outer_fused,
       sift_helpers.agg_fuse_agrees(:'cte_query') AS parity
FROM scans;

CREATE TEMP TABLE keys AS
SELECT id, entity_id, CASE WHEN id % 2 = 0 THEN 'even' ELSE 'odd' END AS kind,
       decode(CASE WHEN id % 2 = 0 THEN '61' ELSE '62' END, 'hex') AS b
FROM facts;
ALTER TABLE keys ADD PRIMARY KEY (id);
CREATE INDEX keys_sift ON keys USING sift_col (id, entity_id, kind, b);
ANALYZE keys;

SELECT $q$
SELECT d.n::text, count(*) FROM facts f JOIN (
  SELECT entity_id, sum(n) AS n FROM (
    SELECT entity_id, id, count(*) AS n FROM keys WHERE %s GROUP BY entity_id, id
  ) per_key GROUP BY entity_id
) d ON d.entity_id = f.entity_id GROUP BY d.n
$q$ AS two_arm \gset

SELECT label,
       jsonb_array_length(jsonb_path_query_array(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")')) AS two_level,
       sift_helpers.agg_arms_in_one_pass(q) AS shared,
       sift_helpers.agg_fuse_agrees(q) AS parity
FROM (VALUES
  (1, 'control', 'application_name', 'odd', 'even', 'true'),
  (2, 'current_setting', 'application_name', 'odd', 'even', $$kind = current_setting('application_name')$$),
  (3, 'output cast', 'bytea_output', 'hex', 'escape', $$b::text = 'a'$$)
) t(n, label, guc, first_value, second_value, predicate)
CROSS JOIN LATERAL (SELECT format(
  'SELECT set_config(%1$L, %2$L, true), 0::bigint UNION ALL %3$s
   UNION ALL SELECT set_config(%1$L, %4$L, true), 0::bigint UNION ALL %5$s',
  guc, first_value, format(:'two_arm', 'true'), second_value, format(:'two_arm', predicate)) AS q) query
CROSS JOIN LATERAL (SELECT pg_temp.plan(q) AS p) plan
ORDER BY n;

\pset format aligned
ROLLBACK;
DROP EXTENSION pg_sift_helpers;
