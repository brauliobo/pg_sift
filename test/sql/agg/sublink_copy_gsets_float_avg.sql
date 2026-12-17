-- Micro-Fix E (hoisted SubLink copy overcount in reads_scannable_walker)
-- + Micro-Fix F (GROUPING SETS with float8 JSONB path avg and overflow fallback)
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 20;
SET random_page_cost = 80;

CREATE TABLE t_entities (
  id int PRIMARY KEY,
  kind text,
  name text
) WITH (autovacuum_enabled = false);
CREATE INDEX t_entities_col ON t_entities USING sift_col (id, kind, name);

CREATE TABLE t_clusters (
  cluster_id int NOT NULL,
  entity_id int NOT NULL,
  deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX t_clusters_active ON t_clusters (cluster_id, entity_id) WHERE deleted_at IS NULL;

CREATE TABLE t_facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamptz,
  doc jsonb
) WITH (autovacuum_enabled = false);
CREATE INDEX t_facts_col ON t_facts USING sift_col (id, entity_id, event_date, deleted_at, doc)
  WITH (
    key_order = 'entity_id, event_date',
    paths = 'doc.* float8',
    scope = 'cluster_id: entity_id -> t_clusters(entity_id, cluster_id) using t_clusters_active max_multiplicity(3)'
  );

INSERT INTO t_entities
SELECT g, CASE WHEN g % 2 = 0 THEN 'type_a' ELSE 'type_b' END, 'ent_' || g
FROM generate_series(1, 20) g;

INSERT INTO t_clusters
SELECT 1, g, NULL FROM generate_series(1, 15) g;

INSERT INTO t_facts
SELECT
  g,
  ((g - 1) % 15) + 1,
  DATE '2023-01-01' + ((g * 7) % 730),
  NULL,
  jsonb_build_object('overall', ((g % 10) + 1)::float8)
FROM generate_series(1, 3000) g;

ANALYZE t_entities, t_clusters, t_facts;

CREATE FUNCTION check_case(
  tag text,
  q text,
  expect_no_cte bool,
  expect_hoist bool,
  min_sift_aggs int,
  expect_no_pg_gagg bool
)
RETURNS TABLE(case_tag text, parity_ok boolean, plan_ok boolean)
LANGUAGE plpgsql AS $$
DECLARE
  r_sift jsonb;
  r_pg   jsonb;
  rec    record;
  cte_scans int := 0;
  hoisted   int := 0;
  sift_aggs int := 0;
  pg_gagg   int := 0;
  is_f1 bool := coalesce(current_setting('sift.test_create_format1', true), 'off') = 'on';
BEGIN
  EXECUTE 'SET LOCAL sift.enable_agg = on';
  EXECUTE 'SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (' || q || ') t' INTO r_sift;
  FOR rec IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    IF rec."QUERY PLAN" LIKE '%CTE Scan on base_facts%' THEN cte_scans := cte_scans + 1; END IF;
    IF rec."QUERY PLAN" LIKE '%sift_hoisted_%' THEN hoisted := hoisted + 1; END IF;
    IF rec."QUERY PLAN" LIKE '%Custom Scan (Sift Aggregate)%' THEN sift_aggs := sift_aggs + 1; END IF;
    IF rec."QUERY PLAN" LIKE '%GroupAggregate%' THEN pg_gagg := pg_gagg + 1; END IF;
  END LOOP;
  EXECUTE 'SET LOCAL sift.enable_agg = off';
  EXECUTE 'SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (' || q || ') t' INTO r_pg;
  EXECUTE 'SET LOCAL sift.enable_agg = on';

  case_tag  := tag;
  parity_ok := (r_sift = r_pg);
  IF is_f1 THEN
    plan_ok := true;
  ELSE
    plan_ok :=
      (CASE WHEN expect_no_cte THEN cte_scans = 0 ELSE cte_scans >= 2 END) AND
      (CASE WHEN expect_hoist  THEN hoisted >= 1   ELSE hoisted = 0    END) AND
      (sift_aggs >= min_sift_aggs) AND
      (CASE WHEN expect_no_pg_gagg THEN pg_gagg = 0 ELSE true END);
  END IF;
  IF NOT parity_ok THEN
    RAISE EXCEPTION '% parity mismatch: sift=% pg=%', tag, r_sift, r_pg;
  END IF;
  IF NOT plan_ok THEN
    RAISE EXCEPTION '% plan mismatch: cte_scans=% hoisted=% sift_aggs=% pg_gagg=%',
      tag, cte_scans, hoisted, sift_aggs, pg_gagg;
  END IF;
  RETURN NEXT;
END;
$$;

-- Target E: shared CTE with hoistable ANY_SUBLINK referencing scannable NOT MATERIALIZED dim CTE 4x + 1x in FROM (5x -> 2*5=10 > CTE_MAX_NESTED_COPIES=8)
RESET seq_page_cost;
RESET random_page_cost;
SET sift.agg_force = on;
SELECT * FROM check_case('Target_E_hoist_copies', $q$
WITH ent AS NOT MATERIALIZED (
  SELECT e.*, 'base'::text AS grp
  FROM t_entities e
  WHERE e.id IN (SELECT c.entity_id FROM t_clusters c WHERE c.deleted_at IS NULL AND c.cluster_id = 1)
),
base_facts AS (
  SELECT f.id, f.entity_id, f.event_date, f.doc, e.kind
  FROM t_facts f
  JOIN ent e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND f.event_date BETWEEN DATE '2023-01-01' AND DATE '2024-12-31'
    AND f.entity_id IN (
      SELECT r.entity_id FROM (
        SELECT cur.entity_id, row_number() OVER (ORDER BY cur.cnt DESC, cur.entity_id) AS rn
        FROM (
          SELECT f1.entity_id, e1.kind, count(f1.id) AS cnt, avg((f1.doc ->> 'overall')::float8) AS val
          FROM t_facts f1 JOIN ent e1 ON e1.id = f1.entity_id
          WHERE f1.deleted_at IS NULL AND f1.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31'
            AND f1.entity_id IN (SELECT e2.id FROM ent e2)
          GROUP BY f1.entity_id, e1.kind
        ) cur
        LEFT JOIN (
          SELECT f2.entity_id, e3.kind, count(f2.id) AS cnt, avg((f2.doc ->> 'overall')::float8) AS val
          FROM t_facts f2 JOIN ent e3 ON e3.id = f2.entity_id
          WHERE f2.deleted_at IS NULL AND f2.event_date BETWEEN DATE '2023-01-01' AND DATE '2023-12-31'
            AND f2.entity_id IN (SELECT e4.id FROM ent e4)
          GROUP BY f2.entity_id, e3.kind
        ) prev ON prev.entity_id = cur.entity_id AND prev.kind = cur.kind
      ) r WHERE r.rn <= 5
    )
)
SELECT 1 AS arm, count(*) AS c, round(avg((doc ->> 'overall')::float8)::numeric, 6) AS a FROM base_facts
UNION ALL
SELECT 2 AS arm, count(*) AS c, round(avg((doc ->> 'overall')::float8)::numeric, 6) AS a FROM base_facts
ORDER BY arm
$q$, true, true, 1, false);
SET sift.agg_force = off;
SET seq_page_cost = 20;
SET random_page_cost = 80;

-- Target E2: non-raising hoisted ANY_SUBLINK lets both UNION ALL arms run Sift Aggregate too (sift_aggs >= 3)
SELECT * FROM check_case('Target_E2_hoist_arms_sift', $q$
WITH ent AS NOT MATERIALIZED (
  SELECT e.*, 'base'::text AS grp
  FROM t_entities e
  WHERE e.id IN (SELECT c.entity_id FROM t_clusters c WHERE c.deleted_at IS NULL AND c.cluster_id = 1)
),
base_facts AS (
  SELECT f.id, f.entity_id, f.event_date, f.doc, e.kind
  FROM t_facts f
  JOIN ent e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND f.event_date BETWEEN DATE '2023-01-01' AND DATE '2024-12-31'
    AND f.entity_id IN (
      SELECT r.entity_id FROM (
        SELECT cur.entity_id, row_number() OVER (ORDER BY cur.cnt DESC, cur.entity_id) AS rn
        FROM (
          SELECT f1.entity_id, e1.kind, count(f1.id) AS cnt
          FROM t_facts f1 JOIN ent e1 ON e1.id = f1.entity_id
          WHERE f1.deleted_at IS NULL AND f1.event_date BETWEEN DATE '2024-01-01' AND DATE '2024-12-31'
            AND f1.entity_id IN (SELECT e2.id FROM ent e2)
          GROUP BY f1.entity_id, e1.kind
        ) cur
        LEFT JOIN (
          SELECT f2.entity_id, e3.kind, count(f2.id) AS cnt
          FROM t_facts f2 JOIN ent e3 ON e3.id = f2.entity_id
          WHERE f2.deleted_at IS NULL AND f2.event_date BETWEEN DATE '2023-01-01' AND DATE '2023-12-31'
            AND f2.entity_id IN (SELECT e4.id FROM ent e4)
          GROUP BY f2.entity_id, e3.kind
        ) prev ON prev.entity_id = cur.entity_id AND prev.kind = cur.kind
      ) r WHERE r.rn <= 5
    )
)
SELECT 1 AS arm, count(*) AS c, round(avg((doc ->> 'overall')::float8)::numeric, 6) AS a FROM base_facts
UNION ALL
SELECT 2 AS arm, count(*) AS c, round(avg((doc ->> 'overall')::float8)::numeric, 6) AS a FROM base_facts
ORDER BY arm
$q$, true, true, 3, false);

-- Negative safety check E1: non-hoistable correlated ANY_SUBLINK still counts all copies (2 * 5 = 10 > 8 -> not inlined)
SELECT * FROM check_case('Neg_E1_correlated_sublink_copies', $q$
WITH ent AS NOT MATERIALIZED (
  SELECT e.*, 'base'::text AS grp
  FROM t_entities e
  WHERE e.id IN (SELECT c.entity_id FROM t_clusters c WHERE c.deleted_at IS NULL AND c.cluster_id = 1)
),
base_facts AS (
  SELECT f.id, f.entity_id, f.event_date, f.doc, e.kind
  FROM t_facts f
  JOIN ent e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND f.event_date BETWEEN DATE '2023-01-01' AND DATE '2024-12-31'
    AND f.entity_id IN (
      SELECT r.entity_id FROM (
        SELECT cur.entity_id, row_number() OVER (ORDER BY cur.cnt DESC, cur.entity_id) AS rn
        FROM (
          SELECT f1.entity_id, e1.kind, count(f1.id) AS cnt
          FROM t_facts f1 JOIN ent e1 ON e1.id = f1.entity_id
          WHERE f1.deleted_at IS NULL AND f1.event_date <= f.event_date
            AND f1.entity_id IN (SELECT e2.id FROM ent e2)
          GROUP BY f1.entity_id, e1.kind
        ) cur
        LEFT JOIN (
          SELECT f2.entity_id, e3.kind, count(f2.id) AS cnt
          FROM t_facts f2 JOIN ent e3 ON e3.id = f2.entity_id
          WHERE f2.deleted_at IS NULL AND f2.event_date >= DATE '2023-01-01'
            AND f2.entity_id IN (SELECT e4.id FROM ent e4)
          GROUP BY f2.entity_id, e3.kind
        ) prev ON prev.entity_id = cur.entity_id AND prev.kind = cur.kind
      ) r WHERE r.rn <= 5
    )
)
SELECT 1 AS arm, count(*) AS c, round(avg((doc ->> 'overall')::float8)::numeric, 6) AS a FROM base_facts
UNION ALL
SELECT 2 AS arm, count(*) AS c, round(avg((doc ->> 'overall')::float8)::numeric, 6) AS a FROM base_facts
ORDER BY arm
$q$, false, false, 0, false);

-- Negative safety check E2: hoistable ANY_SUBLINK with raising float8 cast inside + conditional reader keeps error-raising safety intact
INSERT INTO t_facts VALUES (99998, 20, DATE '2024-06-15', NULL, '{"overall":"bad_float"}'::jsonb);
SELECT * FROM check_case('Neg_E2_hoist_raises_conditional', $q$
WITH ent AS NOT MATERIALIZED (
  SELECT e.*, 'base'::text AS grp
  FROM t_entities e
  WHERE e.id IN (SELECT c.entity_id FROM t_clusters c WHERE c.deleted_at IS NULL AND c.cluster_id = 1)
),
base_facts AS (
  SELECT f.id, f.entity_id, f.event_date, f.doc, e.kind
  FROM t_facts f
  JOIN ent e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND f.entity_id IN (
      SELECT f1.entity_id
      FROM t_facts f1 JOIN ent e1 ON e1.id = f1.entity_id
      WHERE f1.deleted_at IS NULL AND (f1.doc ->> 'overall')::float8 > 0
        AND f1.entity_id IN (SELECT e2.id FROM ent e2)
      GROUP BY f1.entity_id
    )
)
SELECT 1 AS arm, count(*) AS c FROM base_facts WHERE (SELECT count(*) FROM t_entities WHERE id < 0) > 0
UNION ALL
SELECT 2 AS arm, count(*) AS c FROM base_facts WHERE (SELECT count(*) FROM t_entities WHERE id < 0) > 0
ORDER BY arm
$q$, false, false, 0, false);
DELETE FROM t_facts WHERE id = 99998;

-- Target F1: GROUPING SETS with avg((doc ->> 'overall')::float8) (path_avgs > 0 + groupingSets != NIL)
SELECT * FROM check_case('Target_F1_gsets_path_avg', $q$
WITH periods AS (
  SELECT * FROM (VALUES
    ('cur', daterange('2024-01-01', '2024-12-31', '[]')),
    ('prev', daterange('2023-01-01', '2023-12-31', '[]'))
  ) AS p(period, rng)
)
SELECT p.period, f.entity_id,
       round(avg((f.doc ->> 'overall')::float8)::numeric, 6) AS avg_v,
       count((f.doc ->> 'overall')::float8) AS cnt_v,
       count(f.id) FILTER (WHERE (f.doc ->> 'overall')::float8 >= 8.0) AS hi_cnt
FROM t_facts f
JOIN periods p ON f.event_date <@ p.rng
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT c.entity_id FROM t_clusters c WHERE c.deleted_at IS NULL AND c.cluster_id = 1)
GROUP BY GROUPING SETS ((p.period, f.entity_id), (p.period))
ORDER BY p.period, f.entity_id NULLS LAST
$q$, true, false, 1, true);

-- Single-table GROUPING SETS with avg((doc ->> 'overall')::float8)
SELECT * FROM check_case('Target_F1b_single_table_gsets', $q$
SELECT f.entity_id,
       extract(year FROM f.event_date)::int AS yr,
       round(avg((f.doc ->> 'overall')::float8)::numeric, 6) AS avg_v,
       count((f.doc ->> 'overall')::float8) AS cnt_v
FROM t_facts f
WHERE f.deleted_at IS NULL AND f.entity_id <= 5
GROUP BY GROUPING SETS ((f.entity_id, extract(year FROM f.event_date)::int), (f.entity_id), ())
ORDER BY f.entity_id NULLS LAST, yr NULLS LAST
$q$, true, false, 1, true);

-- Target F2: adversarial float8 overflow >= 2^400 triggers exec_agg_use_postgres() fallback on GROUPING SETS
INSERT INTO t_facts VALUES (99999, 1, DATE '2024-06-15', NULL, jsonb_build_object('overall', 1e150::float8));
ANALYZE t_facts;

SELECT * FROM check_case('Target_F2_gsets_overflow_fallback', $q$
WITH periods AS (
  SELECT * FROM (VALUES
    ('cur', daterange('2024-01-01', '2024-12-31', '[]')),
    ('prev', daterange('2023-01-01', '2023-12-31', '[]'))
  ) AS p(period, rng)
)
SELECT p.period, f.entity_id,
       avg((f.doc ->> 'overall')::float8) AS avg_v,
       count((f.doc ->> 'overall')::float8) AS cnt_v
FROM t_facts f
JOIN periods p ON f.event_date <@ p.rng
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT c.entity_id FROM t_clusters c WHERE c.deleted_at IS NULL AND c.cluster_id = 1)
GROUP BY GROUPING SETS ((p.period, f.entity_id), (p.period))
ORDER BY p.period, f.entity_id NULLS LAST
$q$, true, false, 1, true);

-- Target F2b: single-table GROUPING SETS overflow fallback + ReScan inside LATERAL
SELECT * FROM check_case('Target_F2b_gsets_overflow_rescan', $q$
SELECT v.tag, g.entity_id, g.avg_v, g.cnt_v
FROM (VALUES ('a'), ('b')) AS v(tag)
CROSS JOIN LATERAL (
  SELECT f.entity_id,
         avg((f.doc ->> 'overall')::float8) AS avg_v,
         count((f.doc ->> 'overall')::float8) AS cnt_v
  FROM t_facts f
  WHERE f.deleted_at IS NULL AND f.entity_id <= 3
  GROUP BY GROUPING SETS ((f.entity_id), ())
) g
ORDER BY v.tag, g.entity_id NULLS LAST
$q$, true, false, 1, true);

-- Target F2c: parallel workers enabled on GROUPING SETS overflow fallback
SET max_parallel_workers_per_gather = 2;
SET min_parallel_table_scan_size = 0;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;

SELECT * FROM check_case('Target_F2c_gsets_overflow_parallel', $q$
WITH periods AS (
  SELECT * FROM (VALUES
    ('cur', daterange('2024-01-01', '2024-12-31', '[]')),
    ('prev', daterange('2023-01-01', '2023-12-31', '[]'))
  ) AS p(period, rng)
)
SELECT p.period, f.entity_id,
       avg((f.doc ->> 'overall')::float8) AS avg_v,
       count((f.doc ->> 'overall')::float8) AS cnt_v
FROM t_facts f
JOIN periods p ON f.event_date <@ p.rng
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT c.entity_id FROM t_clusters c WHERE c.deleted_at IS NULL AND c.cluster_id = 1)
GROUP BY GROUPING SETS ((p.period, f.entity_id), (p.period))
ORDER BY p.period, f.entity_id NULLS LAST
$q$, true, false, 1, true);

RESET parallel_tuple_cost;
RESET parallel_setup_cost;
RESET min_parallel_table_scan_size;
RESET max_parallel_workers_per_gather;

-- Numeric JSONB path (int8-shredded + non-integer 1.5 -> exec_agg_use_postgres fallback) must NOT promise sort_pathkeys
CREATE TABLE t_num_facts (
  id int PRIMARY KEY,
  a int NOT NULL,
  b int NOT NULL,
  doc jsonb
) WITH (autovacuum_enabled = false);
CREATE INDEX t_num_facts_col ON t_num_facts USING sift_col (id, a, b, doc) WITH (paths = 'doc->num int8');

INSERT INTO t_num_facts
SELECT
  g,
  ((g - 1) % 5) + 1,
  (((g - 1) / 5) % 4) + 1,
  jsonb_build_object('num', (((g - 1) % 5) + 1) * 10 + (((g - 1) / 5) % 4) + 1)
FROM generate_series(1, 1000) g;
INSERT INTO t_num_facts VALUES (1001, 1, 1, '{"num": 1.5}'::jsonb);
ANALYZE t_num_facts;

-- Covers order.c:152 (GROUPING SETS ... ORDER BY a, b LIMIT 5)
SELECT * FROM check_case('Target_G1_num_paths_gsets_order_limit', $q$
SELECT a, b, sum((doc->>'num')::numeric) AS s_num
FROM t_num_facts
GROUP BY GROUPING SETS ((a, b), (a), ())
ORDER BY a, b
LIMIT 5
$q$, true, false, 1, true);

-- Covers rewrite.c:900 (plain GROUP BY ... ORDER BY s_num DESC LIMIT 5)
SELECT * FROM check_case('Target_G2_num_paths_groupby_topk', $q$
SELECT a, b, sum((doc->>'num')::numeric) AS s_num
FROM t_num_facts
GROUP BY a, b
ORDER BY s_num DESC
LIMIT 5
$q$, true, false, 1, true);

RESET seq_page_cost;
RESET random_page_cost;

DROP FUNCTION check_case(text, text, bool, bool, int, bool);
DROP TABLE t_num_facts, t_facts, t_clusters, t_entities;
