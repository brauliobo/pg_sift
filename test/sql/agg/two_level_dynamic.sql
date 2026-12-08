\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_helpers;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=128';
SET join_collapse_limit = 1;

CREATE TABLE t (id int PRIMARY KEY, k int NOT NULL, v int, j jsonb);
INSERT INTO t
SELECT i, i / 101, i % 5,
       jsonb_build_object('a', jsonb_build_array(jsonb_build_object('v', 'a', 'w', 2), jsonb_build_object('v', 'b', 'w', 3)))
FROM generate_series(1, 300) AS i;
CREATE INDEX t_idx ON t USING sift_col (k, id, v, j)
WITH (key_order = 'k', paths = 'j.a[]{v astext, w float8}', buckets = 'j.a[].w: [2, 3]');
CREATE TABLE d1 (k int, v int);
INSERT INTO d1 VALUES (0, 1), (1, 1), (1, 1), (2, 1), (2, NULL), (3, 1), (NULL, 1);
CREATE TABLE d2 (k int, v int);
INSERT INTO d2 VALUES (0, 1), (1, 2), (1, 3), (3, 4);
CREATE TABLE d (k int PRIMARY KEY, v int);
INSERT INTO d VALUES (0, 1), (1, NULL), (2, 3);
VACUUM (FREEZE, ANALYZE) t, d1, d2, d;

CREATE FUNCTION pg_temp.arm(n int) RETURNS text LANGUAGE sql AS $$
  SELECT format('SELECT id, k, %L::int AS b, sum(v) AS s FROM t GROUP BY id, k', n)
$$;

CREATE FUNCTION pg_temp.plan_property(q text, name text, provider text DEFAULT 'Sift Two-Level Aggregate')
RETURNS int LANGUAGE plpgsql AS $$
DECLARE p jsonb;
BEGIN
  EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, FORMAT JSON) ' || q INTO p;
  RETURN (jsonb_path_query_first(p, 'lax $.** ? (@."Custom Plan Provider" == $provider)',
                                  jsonb_build_object('provider', provider))->>name)::int;
END $$;

WITH RECURSIVE x(i, q) AS (
  SELECT 1, pg_temp.arm(1)
  UNION ALL
  SELECT i + 1, format('SELECT * FROM (%s) a UNION ALL %s', q, pg_temp.arm(i + 1)) FROM x WHERE i < 11
)
SELECT format('SELECT b, sum(s), count(DISTINCT id) FROM (%s) a GROUP BY b', q) AS q FROM x WHERE i = 11 \gset
SELECT pg_temp.plan_property(:'q', 'Input Aggregate Count') = 11 AS nested,
       sift_helpers.agg_check(:'q', require_nonempty => true) = 0 AS parity;

SELECT string_agg(pg_temp.arm(i), ' UNION ALL ' ORDER BY i) AS q
FROM generate_series(1, 36) AS i \gset
SELECT sift_helpers.agg_arms_in_one_pass(:'q') = 36 AS fused,
       sift_helpers.agg_check(:'q', require_nonempty => true) = 0 AS parity;
SELECT format('SELECT b, sum(s), count(DISTINCT id) FROM (%s) a GROUP BY b', :'q') AS q \gset
SELECT pg_temp.plan_property(:'q', 'Input Aggregate Count') = 36 AS rollup,
       sift_helpers.agg_check(:'q', require_nonempty => true) = 0 AS parity;

SELECT format($q$
  SELECT d1.k, d2.v, a.b, count(*) AS n, sum(a.s)
  FROM d1 LEFT JOIN (%s UNION ALL %s) a ON d1.k = a.k
  LEFT JOIN d2 ON d2.k = a.k
  GROUP BY d1.k, d2.v, a.b$q$, pg_temp.arm(NULL), pg_temp.arm(1)) AS q \gset
SELECT pg_temp.plan_property(:'q', 'Disjoint Arms') = 2 AS disjoint,
       sift_helpers.agg_check(:'q', require_nonempty => true) = 0 AS parity;

SELECT replace(:'q', 'ON d1.k = a.k', 'ON d1.k = a.k AND d1.v IS NOT NULL') AS q1,
       replace(:'q', 'LEFT JOIN d2 ON d2.k = a.k', 'JOIN d2 ON d2.k = coalesce(a.k, d1.k)') AS q2 \gset
SELECT pg_temp.plan_property(:'q1', 'Disjoint Arms') = 1 AS guarded,
       sift_helpers.agg_check(:'q1', require_nonempty => true) = 0 AS parity;
SELECT pg_temp.plan_property(:'q2', 'Disjoint Arms') = 2 AS matched,
       sift_helpers.agg_check(:'q2', require_nonempty => true) = 0 AS parity;

WITH x AS (
  SELECT string_agg(format('count(coalesce(d.v, CASE i.v WHEN ''a'' THEN 1 END, %s)) AS a%s', g, g),
                    ', ' ORDER BY g) AS inner_aggs,
         string_agg(format('count(a%s) AS b%s', g, g), ', ' ORDER BY g) AS outer_aggs
  FROM generate_series(1, 36) AS g
)
SELECT format($q$
  SELECT b, sum(n), %s FROM (
    SELECT t.id, coalesce(d.v, 0) AS b, count(*) AS n, %s
    FROM t JOIN d USING (k)
    CROSS JOIN LATERAL jsonb_to_recordset(t.j -> 'a') AS i(v text, w float8)
    GROUP BY t.id, b, i.v
  ) a GROUP BY b$q$, outer_aggs, inner_aggs) AS q FROM x \gset
SELECT pg_temp.plan_property(:'q', 'Input Aggregate Count') = 1 AS unnest,
       coalesce(pg_temp.plan_property(:'q', 'Pre-Aggregated Granules') > 0, false) =
         (current_setting('sift.test_create_format1') = 'off') AS preagg,
       sift_helpers.agg_check(:'q', require_nonempty => true) = 0 AS parity;

DROP TABLE t, d1, d2, d;
DROP EXTENSION pg_sift_helpers;
