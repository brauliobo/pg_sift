-- Focused F2 regression test for two-level scope eligibility, CTE scope
-- member verification, and NOT NULL list_lookup WHERE matching:
--   1. Filtered scope CTE + 2-day window + list_lookup WHERE tag IS NOT NULL
--      on a NOT NULL lookup column: quals_match() must ignore tautological
--      attnotnull IS NOT NULL so by_day_cat serves stored granules (preagg > 0,
--      scanned = 0, exact parity) instead of falling back to raw scan under
--      stored = 1.0 pricing.
--   2. Filtered scope CTE + 2-day window over a scope summary with list
--      measures: route->joined must be true for RTE_CTE so runtime verifies
--      scope_members_match() (exact parity, no over-count from unfiltered
--      scope summary) and sift_agg_two_scope_eligible() rejects TWO_ARM_SCOPE
--      so planner does not zero out raw scan cost.
--   3. Direct unfiltered scope over the same scope summary still uses
--      TWO_ARM_SCOPE (Stored summary, 0 intermediate groups, exact parity).

SET sift.test_create_format1 = off;
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET sift.progress_notices = off;
SET sift.async_maintenance = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

DROP SCHEMA IF EXISTS two_scope_elig CASCADE;
CREATE SCHEMA two_scope_elig;
SET search_path = two_scope_elig, public;

CREATE TABLE ents (
  id int PRIMARY KEY,
  tag text NOT NULL,
  kind text NOT NULL
);

CREATE TABLE mem1 (
  g_id int NOT NULL,
  ent_id int NOT NULL,
  PRIMARY KEY (g_id, ent_id)
);

CREATE TABLE maps (
  id int PRIMARY KEY,
  kind text NOT NULL,
  k1 text NOT NULL,
  k2 text NOT NULL,
  tag text NOT NULL
);

CREATE TABLE facts (
  id bigint PRIMARY KEY,
  ent_id int NOT NULL,
  dt date NOT NULL,
  doc jsonb NOT NULL
);

INSERT INTO ents (id, tag, kind)
SELECT g,
       CASE WHEN g <= 100 THEN 'A' ELSE 'B' END,
       't' || (g % 2)
FROM generate_series(1, 200) g;

INSERT INTO mem1 (g_id, ent_id)
SELECT 1, g FROM generate_series(1, 120) g;

INSERT INTO maps (id, kind, k1, k2, tag)
SELECT row_number() OVER (), t, 'c' || c, 's' || s, 'mc' || c
FROM (VALUES ('t0'),('t1')) kt(t)
CROSS JOIN generate_series(1, 4) c
CROSS JOIN generate_series(1, 3) s;

CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

INSERT INTO facts (id, ent_id, dt, doc)
SELECT ((e - 1) * 300 + d)::bigint,
       e,
       DATE '2025-03-01' + (d - 1),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('k1', 'c' || (1 + ((e + d) % 4)), 'k2', 's' || (1 + ((e + d) % 3)), 'val', (4 + ((e + d) % 6))::float8),
         jsonb_build_object('k1', 'c' || (1 + ((e + d + 1) % 4)), 'k2', 's' || (1 + ((e + d + 1) % 3)), 'val', (5 + ((e + d * 2) % 5))::float8)
       ))
FROM generate_series(1, 200) e
CROSS JOIN generate_series(1, 300) d;

CREATE INDEX facts_ent_dt_bt ON facts (ent_id, dt);

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, doc)
  WITH (key_order = 'ent_id, dt',
        paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
        preagg = 'off');

CREATE INDEX scope_a ON facts USING sift_scope (ent_id, dt)
  WITH (base = col_idx, pairs = 'mem1(ent_id, g_id)', refresh = 'manual');

CREATE INDEX by_day_cat ON facts USING sift_preagg (ent_id, dt)
  WITH (
    base = col_idx,
    unnest = 'doc.items',
    dims = tag,
    measures = 'avg(val), count(val), per_fact',
    granularity = granule,
    list_lookup = 'ent_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (tag) where tag IS NOT NULL bypass doc.fixed'
  );

ANALYZE ents, mem1, maps, facts;

CREATE FUNCTION pg_temp.check_case(
  q text,
  OUT parity_diffs bigint,
  OUT picked_two boolean,
  OUT preagg_grans bigint,
  OUT scanned_grans bigint,
  OUT interm_groups bigint,
  OUT scope_stored boolean,
  OUT cost_ge_100 boolean
) LANGUAGE plpgsql AS $$
DECLARE
  p_on jsonb;
  sn jsonb;
BEGIN
  EXECUTE 'SET LOCAL sift.enable_agg = on';
  EXECUTE 'CREATE TEMP TABLE _on ON COMMIT DROP AS ' || q;
  EXECUTE 'SET LOCAL sift.enable_agg = off';
  EXECUTE 'CREATE TEMP TABLE _off ON COMMIT DROP AS ' || q;

  SELECT count(*) INTO parity_diffs FROM (
    (SELECT * FROM _on EXCEPT ALL SELECT * FROM _off)
    UNION ALL
    (SELECT * FROM _off EXCEPT ALL SELECT * FROM _on)
  ) d;
  DROP TABLE _on, _off;

  EXECUTE 'SET LOCAL sift.enable_agg = on';
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO p_on;
  sn := jsonb_path_query_first(p_on, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
  picked_two := sn IS NOT NULL;
  preagg_grans := coalesce((sn->>'Pre-Aggregated Granules')::bigint,
                           (sn->'Sift'->'Granules'->>'Answered From Stored Aggregates')::bigint, 0);
  scanned_grans := coalesce((sn->'Sift'->'Granules'->>'Scanned')::bigint, 0);
  interm_groups := coalesce((sn->>'Intermediate Groups')::bigint, 0);
  scope_stored := coalesce(sn->>'Scope Source', '') = 'Stored summary';
  cost_ge_100 := (p_on->0->'Plan'->>'Total Cost')::numeric >= 100;
END $$;

-- Case 1: mapped 2-day filtered scope CTE with NOT NULL maps.tag
SELECT
  parity_diffs = 0 AS parity_ok,
  picked_two,
  preagg_grans >= 1 AS used_preagg,
  scanned_grans = 0 AS no_raw_scan,
  interm_groups = 0 AS zero_interm
FROM pg_temp.check_case($q$
  WITH scope_e AS MATERIALIZED (
    SELECT e.id, e.kind
    FROM two_scope_elig.ents e
    WHERE e.id IN (SELECT m.ent_id FROM two_scope_elig.mem1 m WHERE m.g_id = 1)
      AND e.tag = 'A'
  ),
  base_f AS NOT MATERIALIZED (
    SELECT f.id, f.ent_id, f.doc, e.kind, 'p1'::text AS per
    FROM two_scope_elig.facts f JOIN scope_e e ON e.id = f.ent_id
    WHERE f.dt >= DATE '2025-12-14' AND f.dt <= DATE '2025-12-15'
  ),
  inner_agg AS (
    SELECT bf.id, bf.per,
           CASE WHEN jsonb_exists(bf.doc, 'fixed') THEN it.k1 ELSE mp.tag END AS cat,
           avg(it.val) AS score,
           count(bf.id) AS tot_n
    FROM base_f bf
    CROSS JOIN LATERAL jsonb_to_recordset(bf.doc['items']) AS it(k1 text, k2 text, val float8)
    LEFT JOIN LATERAL (
      SELECT m.tag FROM two_scope_elig.maps m
      WHERE m.tag IS NOT NULL AND m.kind = bf.kind AND m.k1 = it.k1 AND m.k2 = it.k2
        AND NOT jsonb_exists(bf.doc, 'fixed')
      LIMIT 1
    ) mp ON true
    WHERE it.val IS NOT NULL
      AND CASE WHEN jsonb_exists(bf.doc, 'fixed') THEN it.k1 ELSE mp.tag END IS NOT NULL
    GROUP BY 1, 2, 3
  )
  SELECT cat, per,
         round(avg(score)::numeric, 6) AS avg_score,
         sum(tot_n)::int AS tot_n,
         count(distinct id) AS n_facts
  FROM inner_agg
  GROUP BY 1, 2
  ORDER BY 1, 2
$q$);

-- Rebuild with embedded scope summary holding list measures (no derived preagg)
DROP INDEX by_day_cat, scope_a, col_idx;
CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, doc)
  WITH (key_order = 'ent_id, dt',
        paths = 'doc.items[]{val float8}',
        buckets = 'doc.items[].val: [5.0, 8.0]',
        preagg = 'off',
        scope = 'g_id: ent_id -> mem1(ent_id, g_id) using mem1_pkey');
ANALYZE facts;

-- Case 2: filtered scope CTE (e.tag = 'A') + 2-day window must verify members
-- (exact parity = 0) and must not zero out raw scan cost via TWO_ARM_SCOPE
SELECT
  parity_diffs = 0 AS parity_ok,
  picked_two,
  NOT scope_stored AS not_scope_stored,
  cost_ge_100 AS honest_raw_cost
FROM pg_temp.check_case($q$
  WITH scope_e AS MATERIALIZED (
    SELECT e.id
    FROM two_scope_elig.ents e
    WHERE e.id IN (SELECT m.ent_id FROM two_scope_elig.mem1 m WHERE m.g_id = 1)
      AND e.tag = 'A'
  ),
  base_f AS NOT MATERIALIZED (
    SELECT f.id, f.ent_id, f.doc, 'p1'::text AS per
    FROM two_scope_elig.facts f JOIN scope_e e ON e.id = f.ent_id
    WHERE f.dt >= DATE '2025-12-14' AND f.dt <= DATE '2025-12-15'
  ),
  inner_agg AS (
    SELECT bf.id, bf.per, avg(it.val) AS score, count(bf.id) AS tot_n
    FROM base_f bf
    CROSS JOIN LATERAL jsonb_to_recordset(bf.doc['items']) AS it(val float8)
    WHERE it.val IS NOT NULL
    GROUP BY 1, 2
  )
  SELECT per, round(avg(score)::numeric, 6) AS avg_score,
         sum(tot_n)::int AS tot_n, count(distinct id) AS n_facts
  FROM inner_agg
  GROUP BY 1
  ORDER BY 1
$q$);

-- Case 3: direct unfiltered scope (mem1) still serves from Stored summary
SELECT
  parity_diffs = 0 AS parity_ok,
  picked_two,
  scope_stored,
  interm_groups = 0 AS zero_interm
FROM pg_temp.check_case($q$
  WITH base_f AS NOT MATERIALIZED (
    SELECT f.id, f.ent_id, f.doc, 'p1'::text AS per
    FROM two_scope_elig.facts f
    WHERE f.ent_id IN (SELECT m.ent_id FROM two_scope_elig.mem1 m WHERE m.g_id = 1)
      AND f.dt >= DATE '2025-12-14' AND f.dt <= DATE '2025-12-15'
  ),
  inner_agg AS (
    SELECT bf.id, bf.per, avg(it.val) AS score, count(bf.id) AS tot_n
    FROM base_f bf
    CROSS JOIN LATERAL jsonb_to_recordset(bf.doc['items']) AS it(val float8)
    WHERE it.val IS NOT NULL
    GROUP BY 1, 2
  )
  SELECT per, round(avg(score)::numeric, 6) AS avg_score,
         sum(tot_n)::int AS tot_n, count(distinct id) AS n_facts
  FROM inner_agg
  GROUP BY 1
  ORDER BY 1
$q$);

DROP SCHEMA two_scope_elig CASCADE;
DROP EXTENSION pg_sift;
