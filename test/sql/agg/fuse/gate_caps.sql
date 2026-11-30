CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE TABLE gc_dim AS SELECT g AS k, g % 3 AS v FROM generate_series(0, 39) g;
CREATE TABLE gc_fact AS SELECT g AS k, g % 40 AS j, g % 32 AS v FROM generate_series(1, 6000) g;
CREATE INDEX gc_fact_idx ON gc_fact USING sift_col (k, j, v);
VACUUM (FREEZE, ANALYZE) gc_fact, gc_dim;

WITH predicates AS (
  SELECT string_agg(format('f.v <> %s', g), ' AND ' ORDER BY g) FILTER (WHERE g <= 9) AS a,
         string_agg(format('f.v <> %s', g), ' AND ' ORDER BY g) FILTER (WHERE g > 9) AS b
  FROM generate_series(1, 18) g
)
SELECT format('SELECT %L AS arm, d.v, count(*) FROM gc_fact f JOIN gc_dim d ON f.j = d.k WHERE %%s GROUP BY d.v', 'a') AS arm,
       a, b FROM predicates \gset
SELECT format(:'arm', :'a' || ' AND ' || :'b') AS q1,
       format(replace(:'arm', '''a''', '''b'''), :'a' || ' AND f.v < 31') AS q2,
       format(replace(:'arm', '''a''', '''c'''), :'b' || ' AND f.v > 0') AS q3 \gset
SELECT :'q1' || ' UNION ALL ' || :'q2' AS two,
       :'q1' || ' UNION ALL ' || :'q2' || ' UNION ALL ' || :'q3' AS three \gset
SELECT sift_helpers.agg_arms_in_one_pass(:'two') AS pair,
       sift_helpers.agg_arms_in_one_pass(:'three') AS cohort,
       sift_helpers.agg_fuse_agrees(:'three') AS parity;

DROP TABLE gc_fact, gc_dim;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift;
