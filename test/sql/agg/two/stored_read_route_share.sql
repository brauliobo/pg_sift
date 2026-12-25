-- Regression test for two-level stored preaggregate read costing with a scope route:
--   1. SiftAggScopeRoute.share must survive sift_agg_scope_route_pack/unpack.
--   2. f2_preagg_stored_read_cost and f2_preagg_stored_share must price
--      TWO_ARM_STORED arms against their derived preaggregate (preagg_list)
--      rather than the scope summary index (scope_a), scaling by route->share.
-- Verifies:
--   - Growing scope_a with unrelated scope keys does not inflate Two-Level
--     Aggregate planner cost when Pre-Aggregated Granules is unchanged.
--   - Default planner selects Sift Two-Level Aggregate (Stored Preaggregate Arms=3)
--     with MATERIALIZED scope and fact CTEs, with exact EXCEPT ALL parity.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET sift.progress_notices = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE ents (id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE mem1 (k1 int NOT NULL, ent_id int NOT NULL);
CREATE TABLE maps (id int PRIMARY KEY, kind text NOT NULL, k1 text NOT NULL, k2 text NOT NULL, tag text);
CREATE TABLE facts (
  id bigint PRIMARY KEY,
  ent_id int NOT NULL,
  d date NOT NULL,
  doc jsonb NOT NULL
);

INSERT INTO ents SELECT e, 'k' || (e % 3) FROM generate_series(1, 3000) e;
INSERT INTO mem1 VALUES (1, 1);
INSERT INTO mem1 SELECT 2, e FROM generate_series(1, 10) e;
CREATE UNIQUE INDEX mem1_pk ON mem1 (ent_id, k1);
CREATE INDEX mem1_k1 ON mem1 (k1, ent_id);

INSERT INTO maps
SELECT i, 'k' || (i % 3), 'a' || ((i / 3) % 10), 'b' || ((i / 30) % 10), 't' || (i % 20)
FROM generate_series(0, 299) i;
CREATE UNIQUE INDEX maps_key ON maps (kind, k1, k2) INCLUDE (tag);
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

INSERT INTO facts
SELECT i::bigint,
       1 + ((i - 1) % 3000),
       CASE WHEN ((i - 1) / 3000) = 0 THEN date '2025-01-01' + (i % 10)
            ELSE date '2025-02-01' + (((i - 1) / 3000) * 197 + (i % 197)) % 1050
       END,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('k1', 'a' || (i % 10), 'k2', 'b' || ((i / 10) % 10), 'val', (1 + (i % 9))::float8),
         jsonb_build_object('k1', 'a' || ((i + 3) % 10), 'k2', 'b' || (((i / 10) + 3) % 10), 'val', (1 + ((i + 4) % 9))::float8)
       ))
FROM generate_series(1, 18000) i;

CREATE INDEX by_day ON facts (ent_id, d);
CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, d, doc)
  WITH (key_order = 'd, ent_id', paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}', preagg = 'off');
CREATE INDEX scope_a ON facts USING sift_scope (ent_id, d)
  WITH (base = col_idx, pairs = 'mem1(ent_id, k1)', refresh = 'manual');
CREATE INDEX preagg_list ON facts USING sift_preagg (ent_id, date_trunc('month'::text, d::timestamp))
  WITH (base = col_idx, unnest = 'doc.items', dims = tag, measures = 'avg(val), count(val), per_fact', granularity = granule,
        list_lookup = 'ent_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (tag) where tag IS NOT NULL bypass doc.fixed');

VACUUM (FREEZE, ANALYZE) ents, mem1, maps, facts;

CREATE FUNCTION check_two_level_plan(
  q text,
  OUT picked_two_level boolean,
  OUT stored_arms int,
  OUT preagg_grans int,
  OUT scope_route text,
  OUT total_cost numeric,
  OUT parity_diffs bigint
) LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  two_node jsonb;
BEGIN
  DROP TABLE IF EXISTS _t_on;
  DROP TABLE IF EXISTS _t_off;
  EXECUTE 'CREATE TEMP TABLE _t_on AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE _t_off AS ' || q;
  RESET sift.enable_agg;
  SELECT count(*) INTO parity_diffs FROM (
    (SELECT * FROM _t_on EXCEPT ALL SELECT * FROM _t_off)
    UNION ALL
    (SELECT * FROM _t_off EXCEPT ALL SELECT * FROM _t_on)
  ) d;

  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO plan;
  two_node := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
  picked_two_level := two_node IS NOT NULL;
  stored_arms := COALESCE((two_node->>'Stored Preaggregate Arms')::int, 0);
  preagg_grans := COALESCE((two_node->>'Pre-Aggregated Granules')::int, 0);
  scope_route := COALESCE(two_node->>'Scope Route', '');
  total_cost := round((two_node->>'Total Cost')::numeric, 2);
END $$;

CREATE TEMP TABLE snap (
  pages_before int,
  cost_before numeric,
  grans_before int,
  arms_before int
);

-- Baseline (2 scope keys): snapshot Two-Level Aggregate cost and verify parity
INSERT INTO snap
SELECT
  (SELECT relpages FROM pg_class WHERE oid = 'scope_a'::regclass),
  r.total_cost,
  r.preagg_grans,
  r.stored_arms
FROM check_two_level_plan($q$
  WITH s AS MATERIALIZED (
    SELECT e.id AS ent_id
    FROM ents e
    WHERE e.id IN (SELECT m.ent_id FROM mem1 m WHERE m.k1 = 1)
      AND e.id = 1
  ),
  c AS (
    SELECT 1 AS arm, f.id,
           CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.k1 ELSE mp.tag END AS tag,
           avg(it.val) AS favg, count(f.id) AS cnt
    FROM facts f
    JOIN s ON s.ent_id = f.ent_id
    JOIN ents e ON e.id = f.ent_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS it(k1 text, k2 text, val float8)
    LEFT JOIN LATERAL (
      SELECT m.tag FROM maps m
      WHERE m.tag IS NOT NULL AND m.kind = e.kind AND m.k1 = it.k1 AND m.k2 = it.k2
        AND NOT jsonb_exists(f.doc, 'fixed')
      LIMIT 1
    ) mp ON true
    WHERE f.d >= date '2025-01-01' AND f.d <= date '2025-01-31' AND it.val IS NOT NULL
      AND CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.k1 ELSE mp.tag END IS NOT NULL
    GROUP BY 1, 2, 3
    UNION ALL
    SELECT 2 AS arm, f.id,
           CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.k1 ELSE mp.tag END AS tag,
           avg(it.val) AS favg, count(f.id) AS cnt
    FROM facts f
    JOIN s ON s.ent_id = f.ent_id
    JOIN ents e ON e.id = f.ent_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS it(k1 text, k2 text, val float8)
    LEFT JOIN LATERAL (
      SELECT m.tag FROM maps m
      WHERE m.tag IS NOT NULL AND m.kind = e.kind AND m.k1 = it.k1 AND m.k2 = it.k2
        AND NOT jsonb_exists(f.doc, 'fixed')
      LIMIT 1
    ) mp ON true
    WHERE f.d >= date '2025-01-01' AND f.d <= date '2025-01-31' AND it.val IS NOT NULL
      AND CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.k1 ELSE mp.tag END IS NOT NULL
    GROUP BY 1, 2, 3
    UNION ALL
    SELECT 3 AS arm, f.id,
           CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.k1 ELSE mp.tag END AS tag,
           avg(it.val) AS favg, count(f.id) AS cnt
    FROM facts f
    JOIN s ON s.ent_id = f.ent_id
    JOIN ents e ON e.id = f.ent_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS it(k1 text, k2 text, val float8)
    LEFT JOIN LATERAL (
      SELECT m.tag FROM maps m
      WHERE m.tag IS NOT NULL AND m.kind = e.kind AND m.k1 = it.k1 AND m.k2 = it.k2
        AND NOT jsonb_exists(f.doc, 'fixed')
      LIMIT 1
    ) mp ON true
    WHERE f.d >= date '2025-01-01' AND f.d <= date '2025-01-31' AND it.val IS NOT NULL
      AND CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.k1 ELSE mp.tag END IS NOT NULL
    GROUP BY 1, 2, 3
  )
  SELECT arm, tag, round(avg(favg)::numeric, 6) AS avg_v, sum(cnt) AS tot_cnt, count(DISTINCT id) AS ids
  FROM c GROUP BY 1, 2 ORDER BY 1, 2
$q$) r;

-- Add 2,500 unrelated scope keys so scope_a grows ~80x in relpages
INSERT INTO mem1
SELECT k, 1 + ((k * 37 + j * 13) % 3000)
FROM generate_series(3, 2502) k, generate_series(1, 10) j
ON CONFLICT DO NOTHING;
DROP INDEX scope_a;
CREATE INDEX scope_a ON facts USING sift_scope (ent_id, d)
  WITH (base = col_idx, pairs = 'mem1(ent_id, k1)', refresh = 'manual');
VACUUM (FREEZE, ANALYZE) mem1, maps;

-- Case 1: unrelated scope key growth must not inflate Two-Level Aggregate cost
SELECT
  r.picked_two_level,
  r.stored_arms = 3 AS stored_arms_3,
  r.preagg_grans = snap.grans_before AS same_granules,
  r.scope_route,
  (SELECT relpages FROM pg_class WHERE oid = 'scope_a'::regclass) > snap.pages_before * 10 AS scope_grew,
  r.total_cost <= snap.cost_before * 2.0 AS cost_stable,
  r.parity_diffs
FROM snap,
check_two_level_plan($q$
  WITH s AS MATERIALIZED (
    SELECT e.id AS ent_id
    FROM ents e
    WHERE e.id IN (SELECT m.ent_id FROM mem1 m WHERE m.k1 = 1)
      AND e.id = 1
  ),
  c AS (
    SELECT 1 AS arm, f.id,
           CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.k1 ELSE mp.tag END AS tag,
           avg(it.val) AS favg, count(f.id) AS cnt
    FROM facts f
    JOIN s ON s.ent_id = f.ent_id
    JOIN ents e ON e.id = f.ent_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS it(k1 text, k2 text, val float8)
    LEFT JOIN LATERAL (
      SELECT m.tag FROM maps m
      WHERE m.tag IS NOT NULL AND m.kind = e.kind AND m.k1 = it.k1 AND m.k2 = it.k2
        AND NOT jsonb_exists(f.doc, 'fixed')
      LIMIT 1
    ) mp ON true
    WHERE f.d >= date '2025-01-01' AND f.d <= date '2025-01-31' AND it.val IS NOT NULL
      AND CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.k1 ELSE mp.tag END IS NOT NULL
    GROUP BY 1, 2, 3
    UNION ALL
    SELECT 2 AS arm, f.id,
           CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.k1 ELSE mp.tag END AS tag,
           avg(it.val) AS favg, count(f.id) AS cnt
    FROM facts f
    JOIN s ON s.ent_id = f.ent_id
    JOIN ents e ON e.id = f.ent_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS it(k1 text, k2 text, val float8)
    LEFT JOIN LATERAL (
      SELECT m.tag FROM maps m
      WHERE m.tag IS NOT NULL AND m.kind = e.kind AND m.k1 = it.k1 AND m.k2 = it.k2
        AND NOT jsonb_exists(f.doc, 'fixed')
      LIMIT 1
    ) mp ON true
    WHERE f.d >= date '2025-01-01' AND f.d <= date '2025-01-31' AND it.val IS NOT NULL
      AND CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.k1 ELSE mp.tag END IS NOT NULL
    GROUP BY 1, 2, 3
    UNION ALL
    SELECT 3 AS arm, f.id,
           CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.k1 ELSE mp.tag END AS tag,
           avg(it.val) AS favg, count(f.id) AS cnt
    FROM facts f
    JOIN s ON s.ent_id = f.ent_id
    JOIN ents e ON e.id = f.ent_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS it(k1 text, k2 text, val float8)
    LEFT JOIN LATERAL (
      SELECT m.tag FROM maps m
      WHERE m.tag IS NOT NULL AND m.kind = e.kind AND m.k1 = it.k1 AND m.k2 = it.k2
        AND NOT jsonb_exists(f.doc, 'fixed')
      LIMIT 1
    ) mp ON true
    WHERE f.d >= date '2025-01-01' AND f.d <= date '2025-01-31' AND it.val IS NOT NULL
      AND CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.k1 ELSE mp.tag END IS NOT NULL
    GROUP BY 1, 2, 3
  )
  SELECT arm, tag, round(avg(favg)::numeric, 6) AS avg_v, sum(cnt) AS tot_cnt, count(DISTINCT id) AS ids
  FROM c GROUP BY 1, 2 ORDER BY 1, 2
$q$) r;

-- Case 2: MATERIALIZED scope + fact CTEs under default planner settings
SELECT
  r.picked_two_level,
  r.stored_arms = 3 AS stored_arms_3,
  r.preagg_grans >= 1 AS used_preagg,
  r.scope_route,
  r.parity_diffs
FROM check_two_level_plan($q$
  WITH s AS MATERIALIZED (
    SELECT e.id AS ent_id
    FROM ents e
    WHERE e.id IN (SELECT m.ent_id FROM mem1 m WHERE m.k1 = 1)
      AND e.id = 1
  ),
  base AS MATERIALIZED (
    SELECT f.id, f.ent_id, f.d, e.kind, f.doc
    FROM facts f
    JOIN s ON s.ent_id = f.ent_id
    JOIN ents e ON e.id = f.ent_id
    WHERE f.d >= date '2025-01-01' AND f.d <= date '2025-01-31'
  ),
  c AS (
    SELECT 1 AS arm, b.id,
           CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.k1 ELSE mp.tag END AS tag,
           avg(it.val) AS favg, count(b.id) AS cnt
    FROM base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.doc['items']) AS it(k1 text, k2 text, val float8)
    LEFT JOIN LATERAL (
      SELECT m.tag FROM maps m
      WHERE m.tag IS NOT NULL AND m.kind = b.kind AND m.k1 = it.k1 AND m.k2 = it.k2
        AND NOT jsonb_exists(b.doc, 'fixed')
      LIMIT 1
    ) mp ON true
    WHERE it.val IS NOT NULL
      AND CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.k1 ELSE mp.tag END IS NOT NULL
    GROUP BY 1, 2, 3
    UNION ALL
    SELECT 2 AS arm, b.id,
           CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.k1 ELSE mp.tag END AS tag,
           avg(it.val) AS favg, count(b.id) AS cnt
    FROM base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.doc['items']) AS it(k1 text, k2 text, val float8)
    LEFT JOIN LATERAL (
      SELECT m.tag FROM maps m
      WHERE m.tag IS NOT NULL AND m.kind = b.kind AND m.k1 = it.k1 AND m.k2 = it.k2
        AND NOT jsonb_exists(b.doc, 'fixed')
      LIMIT 1
    ) mp ON true
    WHERE it.val IS NOT NULL
      AND CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.k1 ELSE mp.tag END IS NOT NULL
    GROUP BY 1, 2, 3
    UNION ALL
    SELECT 3 AS arm, b.id,
           CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.k1 ELSE mp.tag END AS tag,
           avg(it.val) AS favg, count(b.id) AS cnt
    FROM base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.doc['items']) AS it(k1 text, k2 text, val float8)
    LEFT JOIN LATERAL (
      SELECT m.tag FROM maps m
      WHERE m.tag IS NOT NULL AND m.kind = b.kind AND m.k1 = it.k1 AND m.k2 = it.k2
        AND NOT jsonb_exists(b.doc, 'fixed')
      LIMIT 1
    ) mp ON true
    WHERE it.val IS NOT NULL
      AND CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.k1 ELSE mp.tag END IS NOT NULL
    GROUP BY 1, 2, 3
  )
  SELECT arm, tag, round(avg(favg)::numeric, 6) AS avg_v, sum(cnt) AS tot_cnt, count(DISTINCT id) AS ids
  FROM c GROUP BY 1, 2 ORDER BY 1, 2
$q$) r;

DROP FUNCTION check_two_level_plan(text);
DROP TABLE facts, maps, mem1, ents;
DROP EXTENSION pg_sift;
