-- Track 4B / Worker 4 (analytics-4b4-dim-theft):
-- 1. dim_price() / seq_cold_discount() + try_facts(): prevent tiny entities_col from stealing
--    facts via false cold-page discount on Seq Scan / Parallel Seq Scan (4B-4A).
-- 2. key_rels() semi-join propagation: keep entity_clusters inside keyed_dim()'s sift_keys
--    subquery when label_maps overflows work_mem (4B-4B).
-- F2-first: full Sift Aggregate plan assertions on Format 2; correctness/no-crash parity on Format 1.

BEGIN;
SET LOCAL client_min_messages = warning;
SET LOCAL jit = off;
SET LOCAL sift.agg_force = off;

CREATE SCHEMA t4b4;
SET LOCAL search_path = t4b4, sift, public;

CREATE TABLE entities (
  id   int PRIMARY KEY,
  kind text NOT NULL
);

CREATE TABLE entity_clusters (
  cluster_id int NOT NULL,
  entity_id  int NOT NULL,
  deleted_at timestamptz
);
CREATE INDEX entity_clusters_active ON entity_clusters (entity_id, cluster_id) WHERE deleted_at IS NULL;
CREATE INDEX entity_clusters_col ON entity_clusters USING sift_col (entity_id, cluster_id);

CREATE TABLE label_maps (
  entity_kind text NOT NULL,
  src_cat     text NOT NULL,
  src_sub     text NOT NULL,
  mapped_cat  text,
  mapped_sub  text,
  scope_id    int
);
CREATE UNIQUE INDEX label_maps_uniq ON label_maps (entity_kind, src_cat, src_sub) WHERE scope_id IS NULL;

CREATE TABLE facts (
  id          int PRIMARY KEY,
  entity_id   int NOT NULL,
  src_id      int NOT NULL,
  prod_id     int,
  event_date  date NOT NULL,
  deleted_at  timestamptz,
  updated_at  timestamptz,
  region_code text,
  comp        text,
  kind        text,
  doc         jsonb,
  notes       jsonb,
  items       jsonb
) WITH (fillfactor = 40);

INSERT INTO entities
SELECT g, CASE WHEN g % 2 = 0 THEN 'type_a' ELSE 'type_b' END
FROM generate_series(1, 50) g;

INSERT INTO entity_clusters SELECT 1, g, NULL FROM generate_series(1, 10) g;
INSERT INTO entity_clusters SELECT 2 + (g % 10), g, NULL FROM generate_series(11, 50) g;

INSERT INTO label_maps
SELECT
  CASE WHEN g % 2 = 0 THEN 'type_a' ELSE 'type_b' END,
  'raw_c' || (g % 25),
  'raw_s' || (g / 25),
  'cat_' || (g % 4),
  'sub_' || (g % 8),
  NULL
FROM generate_series(1, 250) g;
-- Pad label_maps so keyed_dim() index-probe path triggers at work_mem = 512kB
INSERT INTO label_maps
SELECT 'type_a', 'pad_c' || g, 'pad_s' || g, 'cat_0', 'sub_0', NULL
FROM generate_series(1, 5000) g;

INSERT INTO facts
SELECT
  g,
  1 + (g % 50),
  1 + (g % 3),
  CASE WHEN g % 5 = 0 THEN 10 ELSE NULL END,
  DATE '2024-07-01' + ((g * 7) % 720),
  CASE WHEN g % 53 = 0 THEN TIMESTAMPTZ '2026-01-01 00:00:00+00' ELSE NULL END,
  TIMESTAMPTZ '2026-01-01 00:00:00+00',
  CASE WHEN g % 20 = 0 THEN 'US' ELSE 'NL' END,
  CASE (g % 500) WHEN 0 THEN 'Alpha' WHEN 1 THEN 'Beta' ELSE 'Other_' || (g % 500) END,
  CASE WHEN g % 2 = 0 THEN 'k1' ELSE 'k2' END,
  jsonb_build_object('overall', CASE WHEN g % 5 = 0 THEN 10 ELSE 6 + (g % 5) END),
  '[{"kind":"u","body":"hi"}]'::jsonb,
  CASE WHEN g % 2 = 0
       THEN jsonb_build_object(
              'lang', 'en',
              'mapped', true,
              'entries', jsonb_build_array(
                jsonb_build_object('cat', 'cat_1', 'sub', 'sub_1', 'pol', CASE WHEN g % 4 = 0 THEN 'neg' ELSE 'pos' END, 'score', 6 + (g % 5)),
                jsonb_build_object('cat', 'cat_2', 'sub', 'sub_2', 'pol', 'neu', 'score', 7)
              ))
       ELSE jsonb_build_object(
              'lang', 'en',
              'entries', jsonb_build_array(
                jsonb_build_object('cat', 'raw_c1', 'sub', 'raw_s1', 'pol', 'neg', 'score', 5 + (g % 5))
              ))
  END
FROM generate_series(1, 2500) g;

CREATE INDEX entities_col ON entities USING sift_col (id, kind);
CREATE INDEX facts_col ON facts USING sift_col (
  id, entity_id, src_id, prod_id, event_date, deleted_at, updated_at,
  region_code, comp, kind, doc, notes, items
) WITH (
  key_order = 'entity_id, event_date',
  paths = 'doc.* float8, notes[]{kind text}, items.lang astext, items.mapped astext, items.entries[]{cat astext, sub astext, pol astext, score float8}',
  buckets = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]'
);
ANALYZE entities, entity_clusters, label_maps, facts;

CREATE FUNCTION check_4b4(case_id text, sql_text text, wm text, par int, expect_ec_in_keys bool)
RETURNS TABLE(
  id text,
  plan_ok boolean,
  parity_ok boolean,
  inner_ec_ok boolean
) LANGUAGE plpgsql AS $$
DECLARE
  is_f2      boolean := coalesce(current_setting('sift.test_create_format1', true), 'off') <> 'on';
  plan_json  jsonb;
  pg_res     jsonb;
  sift_res   jsonb;
  has_facts  boolean;
  has_bad    boolean;
  has_ec_sub boolean;
BEGIN
  PERFORM set_config('work_mem', wm, true);
  PERFORM set_config('max_parallel_workers_per_gather', par::text, true);
  IF par > 0 THEN
    PERFORM set_config('parallel_setup_cost', '0', true);
    PERFORM set_config('parallel_tuple_cost', '0', true);
    PERFORM set_config('min_parallel_table_scan_size', '0', true);
  ELSE
    PERFORM set_config('parallel_setup_cost', '1000', true);
    PERFORM set_config('parallel_tuple_cost', '0.1', true);
    PERFORM set_config('min_parallel_table_scan_size', '8MB', true);
  END IF;

  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE format('SELECT coalesce(jsonb_agg(t ORDER BY t::text), ''[]''::jsonb) FROM (%s) t', sql_text) INTO pg_res;

  PERFORM set_config('sift.enable_agg', 'on', true);
  EXECUTE format('EXPLAIN (FORMAT JSON) %s', sql_text) INTO plan_json;
  EXECUTE format('SELECT coalesce(jsonb_agg(t ORDER BY t::text), ''[]''::jsonb) FROM (%s) t', sql_text) INTO sift_res;

  WITH RECURSIVE nodes(n, in_rm) AS (
    SELECT plan_json->0->'Plan', false
    UNION ALL
    SELECT elem, in_rm OR (n->>'Node Type' = 'Subquery Scan' AND n->>'Alias' = 'rm')
    FROM nodes, jsonb_array_elements(coalesce(n->'Plans', '[]'::jsonb)) elem
  )
  SELECT
    coalesce(bool_or(n->>'Custom Plan Provider' = 'Sift Aggregate' AND n->>'Index' = 'facts_col'), false),
    coalesce(bool_or(
      (n->>'Relation Name' = 'facts' AND coalesce(n->>'Custom Plan Provider', '') <> 'Sift Aggregate')
      OR (n->>'Custom Plan Provider' = 'Sift Aggregate' AND n->>'Index' = 'entities_col')
    ), false),
    coalesce(bool_or(in_rm AND n->>'Relation Name' = 'entity_clusters'), false)
  INTO has_facts, has_bad, has_ec_sub
  FROM nodes;

  id          := case_id;
  parity_ok   := (pg_res IS NOT DISTINCT FROM sift_res) AND jsonb_array_length(sift_res) > 0;
  plan_ok     := CASE WHEN is_f2 THEN has_facts AND NOT has_bad ELSE true END;
  inner_ec_ok := CASE WHEN is_f2 AND expect_ec_in_keys THEN has_ec_sub ELSE true END;
  RETURN NEXT;
END;
$$;

CREATE TEMP TABLE results (
  id text, plan_ok boolean, parity_ok boolean, inner_ec_ok boolean
) ON COMMIT DROP;

-- 4B-4A: sift_keys pattern with lower(comp) = ANY(...) + entities_col present (serial & parallel)
INSERT INTO results
SELECT * FROM check_4b4('4B-4A_sift_keys_serial', $$
  SELECT DISTINCT e.kind, o.cat, o.sub
  FROM facts f
  JOIN entities e ON e.id = f.entity_id
  CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS o(cat text, sub text, pol text, score float8)
  WHERE f.deleted_at IS NULL
    AND o.score IS NOT NULL
    AND NOT jsonb_exists(f.items, 'mapped')
    AND lower(f.comp) = ANY ('{alpha,beta}'::text[])
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
$$, '4MB', 0, false);

INSERT INTO results
SELECT * FROM check_4b4('4B-4A_sift_keys_parallel', $$
  SELECT DISTINCT e.kind, o.cat, o.sub
  FROM facts f
  JOIN entities e ON e.id = f.entity_id
  CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS o(cat text, sub text, pol text, score float8)
  WHERE f.deleted_at IS NULL
    AND o.score IS NOT NULL
    AND NOT jsonb_exists(f.items, 'mapped')
    AND lower(f.comp) = ANY ('{alpha,beta}'::text[])
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
$$, '4MB', 2, false);

-- 4B-4B: mapped lateral aggregate with lower(comp) = ANY(...) + entity_clusters semi-join
-- At work_mem = 512kB, keyed_dim() runs and must keep entity_clusters inside sift_keys.
INSERT INTO results
SELECT * FROM check_4b4('4B-4B_mapped_4MB', $$
  SELECT f.id,
         CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat,
         round(avg(o.score)::numeric, 4) AS val
  FROM facts f
  JOIN entities e ON e.id = f.entity_id
  CROSS JOIN LATERAL (
    SELECT cat AS src_cat, sub AS src_sub, pol, score
    FROM jsonb_to_recordset(f.items -> 'entries') AS o(cat text, sub text, pol text, score float8)
    WHERE o.score IS NOT NULL
  ) o
  LEFT JOIN LATERAL (
    SELECT lm.mapped_cat, lm.mapped_sub FROM label_maps lm
    WHERE lm.scope_id IS NULL AND lm.mapped_cat IS NOT NULL
      AND lm.entity_kind = e.kind AND lm.src_cat = o.src_cat AND lm.src_sub = o.src_sub
      AND NOT jsonb_exists(f.items, 'mapped')
    LIMIT 1
  ) rm ON true
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
    AND lower(f.comp) = ANY ('{alpha,beta}'::text[])
    AND CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END IS NOT NULL
  GROUP BY f.id, CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END
$$, '4MB', 0, false);

INSERT INTO results
SELECT * FROM check_4b4('4B-4B_mapped_512kB_keyed', $$
  SELECT f.id,
         CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat,
         round(avg(o.score)::numeric, 4) AS val
  FROM facts f
  JOIN entities e ON e.id = f.entity_id
  CROSS JOIN LATERAL (
    SELECT cat AS src_cat, sub AS src_sub, pol, score
    FROM jsonb_to_recordset(f.items -> 'entries') AS o(cat text, sub text, pol text, score float8)
    WHERE o.score IS NOT NULL
  ) o
  LEFT JOIN LATERAL (
    SELECT lm.mapped_cat, lm.mapped_sub FROM label_maps lm
    WHERE lm.scope_id IS NULL AND lm.mapped_cat IS NOT NULL
      AND lm.entity_kind = e.kind AND lm.src_cat = o.src_cat AND lm.src_sub = o.src_sub
      AND NOT jsonb_exists(f.items, 'mapped')
    LIMIT 1
  ) rm ON true
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
    AND lower(f.comp) = ANY ('{alpha,beta}'::text[])
    AND CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END IS NOT NULL
  GROUP BY f.id, CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END
$$, '512kB', 0, true);

SELECT * FROM results ORDER BY id;

ROLLBACK;
