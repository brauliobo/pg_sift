-- Regression test for dual-scope and date-range stored preaggregate read costing:
--   1. sift_agg_scope_route_attach() must not clobber SiftAggScopeRoute.share
--      when called again from sift_agg_add_join_path().
--   2. f2_preagg_stored_read_cost() must scale stored preagg pages by both the
--      preserved route->share and base/range zone-map pruning selectivity so
--      unrelated historical blocks do not inflate non-CTE planner cost.
--   3. Deferred-fenced JSONB SRFs inside sift_keys must fence only sift_keys
--      when PG chooses FunctionScan there, without fencing the enclosing arm.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET sift.progress_notices = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE ents (id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE mem1 (k1 int NOT NULL, ent_id int NOT NULL);
CREATE TABLE mem2 (k2 int NOT NULL, ent_id int NOT NULL);
CREATE TABLE maps (id int PRIMARY KEY, kind text NOT NULL, k1 text NOT NULL, k2 text NOT NULL, tag text);
CREATE TABLE facts (
  id bigint PRIMARY KEY,
  ent_id int NOT NULL,
  d date NOT NULL,
  doc jsonb NOT NULL
);

INSERT INTO ents SELECT e, 'k' || (e % 3) FROM generate_series(1, 2000) e;
INSERT INTO mem1 SELECT 1, e FROM generate_series(1, 1600) e;
INSERT INTO mem1 SELECT 2, e FROM generate_series(1601, 1700) e;
CREATE UNIQUE INDEX mem1_pk ON mem1 (ent_id, k1);
CREATE INDEX mem1_k1 ON mem1 (k1, ent_id);

INSERT INTO mem2 SELECT 1, e FROM generate_series(1, 9) e;
INSERT INTO mem2 SELECT g, 1 + ((g * 37 + j * 13) % 2000)
FROM generate_series(2, 150) g, generate_series(1, 10) j
ON CONFLICT DO NOTHING;
CREATE UNIQUE INDEX mem2_pk ON mem2 (ent_id, k2);
CREATE INDEX mem2_k2 ON mem2 (k2, ent_id);

INSERT INTO maps
SELECT i, 'k' || (i % 3), 'a' || ((i / 3) % 20), 'b' || ((i / 60) % 20), 'tag_' || lpad(i::text, 4, '0')
FROM generate_series(0, 1199) i;
CREATE UNIQUE INDEX maps_key ON maps (kind, k1, k2) INCLUDE (tag);
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

-- Target 31-day window (Jan 2025) + baseline 2024 data
INSERT INTO facts
SELECT e::bigint,
       e,
       date '2025-01-01' + (e % 28),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('k1', 'a' || (e % 20), 'k2', 'b' || ((e / 20) % 20), 'val', (1 + (e % 9))::float8),
         jsonb_build_object('k1', 'a' || ((e + 3) % 20), 'k2', 'b' || (((e / 20) + 3) % 20), 'val', (1 + ((e + 4) % 9))::float8)
       ))
FROM generate_series(1, 9) e;

WITH arr AS (
  SELECT g AS k,
         jsonb_build_object('items', (
           SELECT jsonb_agg(jsonb_build_object(
             'k1', 'a' || ((g + j) % 20),
             'k2', 'b' || (((g / 20) + j) % 20),
             'val', (1 + ((g + j) % 9))::float8
           ))
           FROM generate_series(0, 9) j
         )) AS doc
  FROM generate_series(0, 199) g
)
INSERT INTO facts
SELECT (100 + i)::bigint,
       10 + ((i - 1) % 1990),
       date '2024-01-01' + ((i * 13) % 360),
       arr.doc
FROM generate_series(1, 2000) i
JOIN arr ON arr.k = (i % 200);

CREATE INDEX by_day ON facts (ent_id, d);
CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, d, doc)
  WITH (key_order = 'd, ent_id', paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}', preagg = 'off');
CREATE INDEX scope_small ON facts USING sift_scope (ent_id, d)
  WITH (base = col_idx, pairs = 'mem2(ent_id, k2)', refresh = 'manual');
CREATE INDEX scope_big ON facts USING sift_scope (ent_id, d)
  WITH (base = col_idx, pairs = 'mem1(ent_id, k1)', refresh = 'manual');
CREATE INDEX preagg_day ON facts USING sift_preagg (ent_id, d)
  WITH (base = col_idx, unnest = 'doc.items', dims = tag, measures = 'avg(val), count(val), per_fact', granularity = granule,
        list_lookup = 'ent_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (tag) where tag IS NOT NULL bypass doc.fixed');

VACUUM (FREEZE, ANALYZE) ents, mem1, mem2, maps, facts;

CREATE FUNCTION measure_dual_cost(
  q text,
  OUT picked_two_level boolean,
  OUT non_cte_cost numeric,
  OUT stored_arms int,
  OUT preagg_grans int,
  OUT scope_route text,
  OUT parity_diffs bigint
) LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
BEGIN
  DROP TABLE IF EXISTS _m_on;
  DROP TABLE IF EXISTS _m_off;
  EXECUTE 'CREATE TEMP TABLE _m_on AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE _m_off AS ' || q;
  RESET sift.enable_agg;
  SELECT count(*) INTO parity_diffs FROM (
    (SELECT * FROM _m_on EXCEPT ALL SELECT * FROM _m_off)
    UNION ALL
    (SELECT * FROM _m_off EXCEPT ALL SELECT * FROM _m_on)
  ) d;

  EXECUTE 'EXPLAIN (ANALYZE, SIFT, FORMAT JSON) ' || q INTO plan;
  picked_two_level := COALESCE(plan->0->'Plan'->>'Custom Plan Provider', '') = 'Sift Two-Level Aggregate';
  non_cte_cost := (plan->0->'Plan'->>'Total Cost')::numeric
                  - COALESCE((plan->0->'Plan'->'Plans'->0->>'Total Cost')::numeric, 0);
  stored_arms := COALESCE((plan->0->'Plan'->>'Stored Preaggregate Arms')::int, 0);
  preagg_grans := COALESCE((plan->0->'Plan'->>'Pre-Aggregated Granules')::int, 0);
  scope_route := COALESCE(plan->0->'Plan'->>'Scope Route', '');
END $$;

CREATE TEMP TABLE _metrics (
  phase text,
  case_name text,
  preagg_blocks bigint,
  picked_two_level boolean,
  non_cte_cost numeric,
  stored_arms int,
  preagg_grans int,
  scope_route text,
  parity_diffs bigint
);

CREATE FUNCTION run_dual_cost_phase(phase_name text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  arms text := $a$
    base AS MATERIALIZED (
      SELECT f.id, f.ent_id, f.d, e.kind, f.doc
      FROM facts f
      JOIN s ON s.ent_id = f.ent_id
      JOIN ents e ON e.id = f.ent_id
      WHERE f.d >= date '2025-01-01' AND f.d <= date '2025-01-31'
    ),
    c AS (
      SELECT 1 AS arm, b.id, CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.k1 ELSE mp.tag END AS tag, avg(it.val) AS favg, count(b.id) AS cnt
      FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc['items']) AS it(k1 text, k2 text, val float8)
      LEFT JOIN LATERAL (SELECT m.tag FROM maps m WHERE m.tag IS NOT NULL AND m.kind = b.kind AND m.k1 = it.k1 AND m.k2 = it.k2 AND NOT jsonb_exists(b.doc, 'fixed') LIMIT 1) mp ON true
      WHERE it.val IS NOT NULL AND CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.k1 ELSE mp.tag END IS NOT NULL GROUP BY 1, 2, 3
      UNION ALL
      SELECT 2 AS arm, b.id, CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.k1 ELSE mp.tag END AS tag, avg(it.val) AS favg, count(b.id) AS cnt
      FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc['items']) AS it(k1 text, k2 text, val float8)
      LEFT JOIN LATERAL (SELECT m.tag FROM maps m WHERE m.tag IS NOT NULL AND m.kind = b.kind AND m.k1 = it.k1 AND m.k2 = it.k2 AND NOT jsonb_exists(b.doc, 'fixed') LIMIT 1) mp ON true
      WHERE it.val IS NOT NULL AND CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.k1 ELSE mp.tag END IS NOT NULL GROUP BY 1, 2, 3
      UNION ALL
      SELECT 3 AS arm, b.id, CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.k1 ELSE mp.tag END AS tag, avg(it.val) AS favg, count(b.id) AS cnt
      FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc['items']) AS it(k1 text, k2 text, val float8)
      LEFT JOIN LATERAL (SELECT m.tag FROM maps m WHERE m.tag IS NOT NULL AND m.kind = b.kind AND m.k1 = it.k1 AND m.k2 = it.k2 AND NOT jsonb_exists(b.doc, 'fixed') LIMIT 1) mp ON true
      WHERE it.val IS NOT NULL AND CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.k1 ELSE mp.tag END IS NOT NULL GROUP BY 1, 2, 3
    )
    SELECT arm, tag, round(avg(favg)::numeric, 6) AS avg_v, sum(cnt) AS tot_cnt, count(DISTINCT id) AS ids
    FROM c GROUP BY 1, 2 ORDER BY 1, 2
  $a$;
  q_dual text := $q$
    WITH s AS MATERIALIZED (
      SELECT e.id AS ent_id FROM ents e
      WHERE e.id IN (SELECT m.ent_id FROM mem1 m WHERE m.k1 = 1 UNION SELECT m.ent_id FROM mem1 m WHERE m.k1 = 2)
        AND e.id IN (SELECT m.ent_id FROM mem2 m WHERE m.k2 = 1)
    ), $q$ || arms;
  q_big text := $q$
    WITH s AS MATERIALIZED (
      SELECT e.id AS ent_id FROM ents e
      WHERE e.id IN (SELECT m.ent_id FROM mem1 m WHERE m.k1 = 1)
    ), $q$ || arms;
  q_narrow text := $q$
    WITH s AS MATERIALIZED (
      SELECT e.id AS ent_id FROM ents e
      WHERE e.id IN (SELECT m.ent_id FROM mem1 m WHERE m.k1 = 1 UNION SELECT m.ent_id FROM mem1 m WHERE m.k1 = 2)
        AND e.id IN (SELECT m.ent_id FROM mem2 m WHERE m.k2 = 1)
        AND e.id <= 3
    ), $q$ || arms;
  blks bigint;
  r record;
BEGIN
  SELECT pg_relation_size('preagg_day'::regclass) / 8192 INTO blks;
  SELECT * INTO r FROM measure_dual_cost(q_dual);
  INSERT INTO _metrics VALUES (phase_name, 'dual_scope', blks, r.picked_two_level, r.non_cte_cost, r.stored_arms, r.preagg_grans, r.scope_route, r.parity_diffs);
  SELECT * INTO r FROM measure_dual_cost(q_big);
  INSERT INTO _metrics VALUES (phase_name, 'big_scope_31d', blks, r.picked_two_level, r.non_cte_cost, r.stored_arms, r.preagg_grans, r.scope_route, r.parity_diffs);
  SELECT * INTO r FROM measure_dual_cost(q_narrow);
  INSERT INTO _metrics VALUES (phase_name, 'dual_scope_narrow', blks, r.picked_two_level, r.non_cte_cost, r.stored_arms, r.preagg_grans, r.scope_route, r.parity_diffs);
END $$;

SELECT run_dual_cost_phase('before');

-- Add 9 unrelated historical years (2015..2023) for unrelated entities (e >= 10)
WITH arr AS (
  SELECT g AS k,
         jsonb_build_object('items', (
           SELECT jsonb_agg(jsonb_build_object(
             'k1', 'a' || ((g + j) % 20),
             'k2', 'b' || (((g / 20) + j) % 20),
             'val', (1 + ((g + j) % 9))::float8
           ))
           FROM generate_series(0, 9) j
         )) AS doc
  FROM generate_series(0, 199) g
)
INSERT INTO facts
SELECT (10000 + i)::bigint,
       10 + ((i - 1) % 1990),
       date '2015-01-01' + ((i * 31) % 3280),
       arr.doc
FROM generate_series(1, 30000) i
JOIN arr ON arr.k = (i % 200);

REINDEX INDEX col_idx;
REINDEX INDEX scope_small;
REINDEX INDEX scope_big;
REINDEX INDEX preagg_day;
VACUUM (FREEZE, ANALYZE) facts;

SELECT run_dual_cost_phase('after');

SELECT
  b.case_name,
  a.preagg_blocks > b.preagg_blocks * 4 AS preagg_grew,
  b.picked_two_level AND a.picked_two_level AS kept_two_level,
  b.stored_arms = 3 AND a.stored_arms = 3 AS kept_stored_arms,
  b.preagg_grans = 3 AND a.preagg_grans = 3 AS kept_preagg_grans,
  a.scope_route,
  b.parity_diffs = 0 AND a.parity_diffs = 0 AS exact_parity,
  a.non_cte_cost <= 2.5 * b.non_cte_cost AS bounded_cost
FROM _metrics b
JOIN _metrics a ON a.case_name = b.case_name
WHERE b.phase = 'before' AND a.phase = 'after'
ORDER BY b.case_name;

DROP FUNCTION run_dual_cost_phase(text);
DROP FUNCTION measure_dual_cost(text);
DROP TABLE facts, maps, mem2, mem1, ents;
DROP EXTENSION pg_sift;
