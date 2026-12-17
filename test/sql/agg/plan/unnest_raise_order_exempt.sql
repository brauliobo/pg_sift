-- Analytics Track 4B-1: raise-order exemptions for parameterized F2 unnest cuts (4B-1A)
-- and aggregate/SELECT JSONB casts with row-dropping joins + LEFT JOIN LATERAL (4B-1B).
-- Verifies F2 Custom Scan (Sift Aggregate) on facts_col with zero fallback scans,
-- exact PG-vs-Sift result/error parity, outside-cut non-raising and inside-cut 22P02
-- soundness guardrails, and Format 1 correctness/no-crash parity.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

BEGIN;
CREATE SCHEMA t4b1_ro;
SET LOCAL search_path = t4b1_ro, sift, public;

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

CREATE TABLE facts (
  id          int PRIMARY KEY,
  entity_id   int NOT NULL,
  event_date  date NOT NULL,
  deleted_at  timestamptz,
  doc         jsonb,
  items       jsonb
) WITH (fillfactor = 40);

INSERT INTO entities
SELECT g, CASE WHEN g % 2 = 0 THEN 'type_a' ELSE 'type_b' END
FROM generate_series(1, 50) g;

-- cluster 1 = 10/50 entities (20%), cluster 99 = 2/50 entities (4%, parameterized probe into cut)
INSERT INTO entity_clusters SELECT 1,  g, NULL FROM generate_series(1, 10) g;
INSERT INTO entity_clusters SELECT 99, g, NULL FROM generate_series(1, 2) g;
INSERT INTO entity_clusters SELECT 2 + (g % 10), g, NULL FROM generate_series(11, 50) g;

INSERT INTO facts
SELECT
  g,
  1 + (g % 50),
  DATE '2024-07-01' + ((g * 7) % 720),
  CASE WHEN g % 53 = 0 THEN TIMESTAMPTZ '2026-01-01 00:00:00+00' ELSE NULL END,
  jsonb_build_object(
    'overall', CASE WHEN g % 5 = 0 THEN 10 ELSE 6 + (g % 5) END,
    'metric_a', 7 + (g % 4),
    'metric_a_sub', 8
  ),
  CASE WHEN g % 2 = 0
       THEN jsonb_build_object(
              'entries', jsonb_build_array(
                jsonb_build_object('cat', 'cat_1', 'sub', 'sub_1', 'pol', CASE WHEN g % 4 = 0 THEN 'neg' ELSE 'pos' END, 'score', 6 + (g % 5)),
                jsonb_build_object('cat', 'cat_2', 'sub', 'sub_2', 'pol', 'neu', 'score', 7)
              ))
       ELSE jsonb_build_object(
              'entries', jsonb_build_array(
                jsonb_build_object('cat', 'raw_c1', 'sub', 'raw_s1', 'pol', 'neg', 'score', 5 + (g % 5))
              ))
  END
FROM generate_series(1, 2500) g;

CREATE INDEX facts_col ON facts USING sift_col (
  id, entity_id, event_date, deleted_at, doc, items
) WITH (
  key_order = 'entity_id, event_date',
  paths = 'doc.* float8, items.entries[]{cat astext, sub astext, pol astext, score float8}',
  buckets = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]'
);
CREATE INDEX facts_btree ON facts (entity_id, event_date, deleted_at);

CREATE TABLE facts_f1 (LIKE facts) WITH (fillfactor = 40);
INSERT INTO facts_f1 SELECT * FROM facts;
SET LOCAL sift.test_create_format1 = on;
CREATE INDEX facts_f1_col ON facts_f1 USING sift_col (
  id, entity_id, event_date, deleted_at, doc, items
) WITH (
  key_order = 'entity_id, event_date',
  paths = 'doc.* float8, items.entries[]{cat astext, sub astext, pol astext, score float8}',
  buckets = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]'
);
SET LOCAL sift.test_create_format1 = off;
CREATE INDEX facts_f1_btree ON facts_f1 (entity_id, event_date, deleted_at);

ANALYZE entities, entity_clusters, facts, facts_f1;

CREATE FUNCTION check_case(case_id text, sql_text text)
RETURNS TABLE(
  id text,
  plan_ok boolean,
  parity_ok boolean,
  has_facts_sift_agg boolean,
  bad_nodes text,
  why_used boolean,
  why_slug text,
  outcome text
) LANGUAGE plpgsql AS $$
DECLARE
  plan_json jsonb;
  pg_res    text;
  sift_res  text;
  bad_arr   text[];
  w_used    boolean;
  w_slug    text;
BEGIN
  BEGIN
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE format('SELECT coalesce(jsonb_agg(t ORDER BY t::text), ''[]''::jsonb)::text FROM (%s) t', sql_text) INTO pg_res;
  EXCEPTION WHEN OTHERS THEN
    pg_res := 'ERR:' || SQLSTATE;
  END;

  PERFORM set_config('sift.enable_agg', 'on', true);
  EXECUTE format('EXPLAIN (FORMAT JSON) %s', sql_text) INTO plan_json;
  BEGIN
    EXECUTE format('SELECT coalesce(jsonb_agg(t ORDER BY t::text), ''[]''::jsonb)::text FROM (%s) t', sql_text) INTO sift_res;
  EXCEPTION WHEN OTHERS THEN
    sift_res := 'ERR:' || SQLSTATE;
  END;

  WITH RECURSIVE nodes(n) AS (
    SELECT plan_json->0->'Plan'
    UNION ALL
    SELECT elem FROM nodes, jsonb_array_elements(coalesce(n->'Plans', '[]'::jsonb)) elem
  )
  SELECT
    coalesce(bool_or(n->>'Custom Plan Provider' = 'Sift Aggregate' AND n->>'Index' = 'facts_col'), false),
    array_agg(DISTINCT coalesce(n->>'Custom Plan Provider', n->>'Node Type') || coalesce('(' || coalesce(n->>'Index', n->>'Relation Name', n->>'CTE Name') || ')', ''))
      FILTER (WHERE
        (n->>'Relation Name' = 'facts' AND coalesce(n->>'Custom Plan Provider', '') <> 'Sift Aggregate')
      )
  INTO has_facts_sift_agg, bad_arr
  FROM nodes;

  SELECT a.used, coalesce(a.slug, '') INTO w_used, w_slug FROM sift.explain_why(sql_text) a WHERE a.arm = 'single' LIMIT 1;

  id        := case_id;
  parity_ok := (pg_res IS NOT DISTINCT FROM sift_res);
  bad_nodes := coalesce(array_to_string(bad_arr, ', '), '');
  plan_ok   := has_facts_sift_agg AND (bad_arr IS NULL OR cardinality(bad_arr) = 0);
  why_used  := coalesce(w_used, false);
  why_slug  := coalesce(w_slug, '');
  outcome   := CASE WHEN sift_res LIKE 'ERR:%' THEN sift_res ELSE 'OK' END;
  RETURN NEXT;
END;
$$;

CREATE FUNCTION check_f1_parity(case_id text, sql_text text)
RETURNS TABLE(id text, parity_ok boolean, outcome text) LANGUAGE plpgsql AS $$
DECLARE
  pg_res   text;
  sift_res text;
BEGIN
  BEGIN
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE format('SELECT coalesce(jsonb_agg(t ORDER BY t::text), ''[]''::jsonb)::text FROM (%s) t', sql_text) INTO pg_res;
  EXCEPTION WHEN OTHERS THEN
    pg_res := 'ERR:' || SQLSTATE;
  END;
  BEGIN
    PERFORM set_config('sift.enable_agg', 'on', true);
    EXECUTE format('SELECT coalesce(jsonb_agg(t ORDER BY t::text), ''[]''::jsonb)::text FROM (%s) t', sql_text) INTO sift_res;
  EXCEPTION WHEN OTHERS THEN
    sift_res := 'ERR:' || SQLSTATE;
  END;
  id := case_id;
  parity_ok := (pg_res IS NOT DISTINCT FROM sift_res);
  outcome := CASE WHEN sift_res LIKE 'ERR:%' THEN sift_res ELSE 'OK' END;
  RETURN NEXT;
END;
$$;

CREATE FUNCTION check_pg_nested_plan(case_id text, fact_rel text, outer_node text, sql_text text)
RETURNS TABLE(id text, has_outer_join_filter boolean, has_param_fact_scan boolean) LANGUAGE plpgsql AS $$
DECLARE
  plan_json jsonb;
BEGIN
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE format('EXPLAIN (FORMAT JSON) %s', sql_text) INTO plan_json;
  WITH RECURSIVE nodes(n) AS (
    SELECT plan_json->0->'Plan'
    UNION ALL
    SELECT elem FROM nodes, jsonb_array_elements(coalesce(n->'Plans', '[]'::jsonb)) elem
  )
  SELECT
    coalesce(bool_or(n->>'Node Type' = 'Nested Loop' AND coalesce(n->>'Join Filter', '') LIKE '%c_id%' AND EXISTS (
      SELECT 1 FROM jsonb_array_elements(coalesce(n->'Plans', '[]'::jsonb)) c WHERE c->>'Node Type' = outer_node
    )), false),
    coalesce(bool_or(n->>'Relation Name' = fact_rel AND n->>'Node Type' IN ('Bitmap Heap Scan', 'Index Scan') AND coalesce(n->>'Filter', '') LIKE '%overall%'), false)
  INTO has_outer_join_filter, has_param_fact_scan
  FROM nodes;
  id := case_id;
  RETURN NEXT;
END;
$$;

-- 4B-1A: JSONB float8 cast in WHERE beside selective semi-join (cluster 99 puts facts in cut) + periods + jsonb_each
SELECT * FROM check_case('4B-1A_score_eq_10', $$
  WITH periods AS (
    SELECT * FROM (VALUES
      ('cur',  daterange('2025-07-01', '2026-06-30', '[]')),
      ('prev', daterange('2024-07-01', '2025-06-30', '[]'))
    ) AS p(period, range)
  )
  SELECT p.period, split_part(r.key, '_', 1) AS cat,
         round(avg((r.value #>> '{}')::float8)::numeric, 4) AS val,
         count(DISTINCT f.id) AS n
  FROM facts f
  JOIN periods p ON f.event_date <@ p.range
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (99))
    AND ((f.doc ->> 'overall')::float8 = 10)
  GROUP BY p.period, split_part(r.key, '_', 1)
$$);

-- 4B-1B: Aggregate JSONB float8 cast (max((doc->>'overall')::float8)) + LEFT JOIN LATERAL jsonb_to_recordset
SELECT * FROM check_case('4B-1B_agg_cast_left_lat', $$
  SELECT f.id, f.entity_id, e.kind,
         round(max((f.doc ->> 'overall')::float8)::numeric, 4) AS doc_val,
         round(avg(o.score)::numeric, 4) AS item_val
  FROM facts f
  JOIN entities e ON e.id = f.entity_id
  LEFT JOIN LATERAL (
    SELECT cat, sub, pol, score
    FROM jsonb_to_recordset(f.items -> 'entries') AS o(cat text, sub text, pol text, score float8)
    WHERE o.score IS NOT NULL
  ) o ON true
  WHERE f.deleted_at IS NULL
    AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
  GROUP BY f.id, f.entity_id, e.kind
$$);

-- 4B-1A superset + mixed paths: PG keeps both Parallel Seq Scan (sorted) and parameterized Bitmap Heap Scan (total),
-- and sf_rels {entities, entity_clusters} is a superset of req {entities}.
SAVEPOINT sp_superset;
SET LOCAL max_parallel_workers_per_gather = 2;
SET LOCAL parallel_setup_cost = 0;
SET LOCAL min_parallel_table_scan_size = 0;
SET LOCAL parallel_tuple_cost = 150;
SET LOCAL random_page_cost = 4;
SET LOCAL enable_indexscan = off;

SELECT * FROM check_case('4B-1A_superset_mixed_paths', $$
  WITH periods AS (
    SELECT * FROM (VALUES
      ('cur',  daterange('2025-07-01', '2026-06-30', '[]')),
      ('prev', daterange('2024-07-01', '2025-06-30', '[]'))
    ) AS p(period, range)
  )
  SELECT p.period, e.kind, split_part(r.key, '_', 1) AS cat,
         round(avg((r.value #>> '{}')::float8)::numeric, 4) AS val,
         count(DISTINCT f.id) AS n
  FROM facts f
  JOIN entities e ON e.id = f.entity_id
  JOIN periods p ON f.event_date <@ p.range
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
    AND ((f.doc ->> 'overall')::float8 = 10)
  GROUP BY p.period, e.kind, split_part(r.key, '_', 1)
  ORDER BY p.period, e.kind, cat
$$);

UPDATE facts SET doc = '{"overall":"bad_num","metric_a":8}'::jsonb WHERE id = 14;
SELECT * FROM check_case('4B-1A_superset_outside_cut', $$
  WITH periods AS (
    SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2026-06-30', '[]'))) AS p(period, range)
  )
  SELECT p.period, e.kind, split_part(r.key, '_', 1) AS cat,
         round(avg((r.value #>> '{}')::float8)::numeric, 4) AS val,
         count(DISTINCT f.id) AS n
  FROM facts f
  JOIN entities e ON e.id = f.entity_id
  JOIN periods p ON f.event_date <@ p.range
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
    AND ((f.doc ->> 'overall')::float8 = 10)
  GROUP BY p.period, e.kind, split_part(r.key, '_', 1)
$$);

-- Soundness: when PG's cheapest total path is unparameterized Parallel Hash Semi Join (alongside parameterized sorted),
-- Sift takes unparam_cut_safe with quals_first = true (never star-filtering ahead of WHERE) so outside-cut 22P02 matches PG.
SET LOCAL parallel_tuple_cost = 0.01;
SET LOCAL random_page_cost = 4;
SET LOCAL enable_indexscan = on;
SELECT id, parity_ok, why_used, why_slug, outcome FROM check_case('4B-1A_unparam_total_sound', $$
  WITH periods AS (
    SELECT * FROM (VALUES
      ('cur',  daterange('2025-07-01', '2026-06-30', '[]')),
      ('prev', daterange('2024-07-01', '2025-06-30', '[]'))
    ) AS p(period, range)
  )
  SELECT p.period, split_part(r.key, '_', 1) AS cat,
         round(avg((r.value #>> '{}')::float8)::numeric, 4) AS val,
         count(DISTINCT f.id) AS n
  FROM facts f
  JOIN periods p ON f.event_date <@ p.range
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
    AND ((f.doc ->> 'overall')::float8 = 10)
  GROUP BY p.period, split_part(r.key, '_', 1)
$$);
ROLLBACK TO SAVEPOINT sp_superset;

-- Unparameterized Seq Scan wins over dominated parameterized Bitmap Heap Scan:
-- quals_first = true gives Sift Aggregate with exact clean, outside-cut 22P02, and empty-dim parity.
SAVEPOINT sp_unparam_win;
SET LOCAL max_parallel_workers_per_gather = 0;
SELECT * FROM check_case('4B-1A_unparam_win_clean', $$
  SELECT split_part(r.key, '_', 1) AS cat,
         round(avg((r.value #>> '{}')::float8)::numeric, 4) AS val
  FROM facts f
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND f.event_date >= '2024-07-01' AND f.event_date <= '2026-06-30'
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1, 2, 3, 4))
    AND ((f.doc ->> 'overall')::float8 = 10)
  GROUP BY split_part(r.key, '_', 1)
$$);

UPDATE facts SET doc = '{"overall":"bad_num","metric_a":8}'::jsonb WHERE id = 2497;
SELECT * FROM check_case('4B-1A_unparam_win_outside_err', $$
  SELECT split_part(r.key, '_', 1) AS cat,
         round(avg((r.value #>> '{}')::float8)::numeric, 4) AS val
  FROM facts f
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND f.event_date >= '2024-07-01' AND f.event_date <= '2026-06-30'
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1, 2, 3, 4))
    AND ((f.doc ->> 'overall')::float8 = 10)
  GROUP BY split_part(r.key, '_', 1)
$$);

DELETE FROM entity_clusters;
SELECT * FROM check_case('4B-1A_unparam_win_empty_dim', $$
  SELECT split_part(r.key, '_', 1) AS cat,
         round(avg((r.value #>> '{}')::float8)::numeric, 4) AS val
  FROM facts f
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND f.event_date >= '2024-07-01' AND f.event_date <= '2026-06-30'
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1, 2, 3, 4))
    AND ((f.doc ->> 'overall')::float8 = 10)
  GROUP BY split_part(r.key, '_', 1)
$$);
ROLLBACK TO SAVEPOINT sp_unparam_win;

-- Soundness: when dim_a (entity_clusters) drives NestLoop probe on facts and dim_b (fact_tags) joins above it,
-- a bad row matching dim_a but failing dim_b must raise 22P02 identically to PG (never suppressed by star filter).
SAVEPOINT sp_above;
CREATE TABLE fact_tags (
  fact_id int PRIMARY KEY,
  tag     text NOT NULL
);
INSERT INTO fact_tags SELECT g, CASE WHEN g % 2 = 0 THEN 'keep' ELSE 'drop' END FROM generate_series(1, 2500) g;
UPDATE facts SET doc = '{"overall":"bad_num","metric_a":8}'::jsonb
WHERE id = (SELECT id FROM facts WHERE deleted_at IS NULL AND entity_id = 2 AND id % 2 = 1 LIMIT 1);
ANALYZE fact_tags;

SELECT id, parity_ok, why_used, why_slug, outcome FROM check_case('4B-1A_dim_above_nestloop', $$
  SELECT t.tag, split_part(r.key, '_', 1) AS cat,
         round(avg((r.value #>> '{}')::float8)::numeric, 4) AS val
  FROM facts f
  JOIN fact_tags t ON t.fact_id = f.id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (99))
    AND t.tag <> 'drop'
    AND ((f.doc ->> 'overall')::float8 = 10)
  GROUP BY t.tag, split_part(r.key, '_', 1)
$$);

SELECT id, parity_ok, why_used, why_slug, outcome FROM check_case('4B-1A_dim_above_nestloop_lim', $$
  SELECT t.tag, split_part(r.key, '_', 1) AS cat,
         round(avg((r.value #>> '{}')::float8)::numeric, 4) AS val
  FROM facts f
  JOIN fact_tags t ON t.fact_id = f.id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (99))
    AND t.tag <> 'drop'
    AND ((f.doc ->> 'overall')::float8 = 10)
  GROUP BY t.tag, split_part(r.key, '_', 1)
  ORDER BY t.tag LIMIT 1
$$);
ROLLBACK TO SAVEPOINT sp_above;

-- Soundness (Neon Batch I2): nested NestLoop where outer dim_b joins above inner NestLoop(dim_a -> ParamBitmapHeapScan(facts)):
-- dim_b's join filter executes AFTER facts's raising Filter, so Sift MUST refuse single:join and match PG's 22P02
-- on both sift_col and sift_table under default GUCs (sift.agg_force = off), never silently returning 0 rows.
SAVEPOINT sp_nested_nest;
CREATE TABLE dim_a_n (cluster_id int NOT NULL, entity_id int NOT NULL);
CREATE TABLE dim_b_n (id int PRIMARY KEY, c_id int NOT NULL, tag text NOT NULL);
CREATE TABLE facts_c_n (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  c_id int NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamptz,
  doc jsonb
) WITH (fillfactor = 40);
CREATE TABLE facts_t_n (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  c_id int NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamptz,
  doc jsonb
) USING sift_table;
SELECT sift.table_set_paths('facts_t_n', 'doc', 'doc.* float8');
INSERT INTO dim_a_n SELECT 99, g FROM generate_series(1, 8) g;
INSERT INTO dim_a_n SELECT 1, g FROM generate_series(9, 1000) g;
INSERT INTO dim_b_n SELECT g, 1 + (g % 2), CASE WHEN g = 1 THEN 'rare' ELSE 'common' END FROM generate_series(1, 2000) g;
INSERT INTO facts_c_n
SELECT g, 1 + (g % 1000), 1 + (g % 2), DATE '2025-08-01', NULL,
       jsonb_build_object(
         'overall', CASE WHEN g % 5 = 0 AND (1 + (g % 2)) = 1 THEN 10 ELSE 7 END,
         'p1', md5(g::text), 'p2', md5((g+1)::text), 'p3', md5((g+2)::text), 'p4', md5((g+3)::text),
         'p5', md5((g+4)::text), 'p6', md5((g+5)::text), 'p7', md5((g+6)::text), 'p8', md5((g+7)::text)
       )
FROM generate_series(1, 50000) g;
INSERT INTO facts_t_n SELECT * FROM facts_c_n;
CREATE INDEX facts_c_n_col ON facts_c_n USING sift_col (id, entity_id, c_id, event_date, deleted_at, doc)
  WITH (key_order = 'entity_id, event_date', paths = 'doc.* float8');
CREATE INDEX facts_c_n_btree ON facts_c_n (entity_id, event_date, deleted_at);
CREATE INDEX facts_t_n_btree ON facts_t_n (entity_id, event_date, deleted_at);
DO $$ BEGIN PERFORM sift.table_maintain('facts_t_n'); END $$;
ANALYZE dim_a_n, dim_b_n, facts_c_n, facts_t_n;

UPDATE facts_c_n SET doc = '{"overall":"bad_num"}'::jsonb
WHERE id = (SELECT id FROM facts_c_n WHERE entity_id = 1 AND c_id = 1 LIMIT 1);
UPDATE facts_t_n SET doc = '{"overall":"bad_num"}'::jsonb
WHERE id = (SELECT id FROM facts_t_n WHERE entity_id = 1 AND c_id = 1 LIMIT 1);

-- Confirm PG's own plan is NestLoop(outer = dim_b_n, inner = NestLoop(dim_a_n -> BitmapHeapScan/IndexScan(facts)))
SAVEPOINT sp_nested_explain;
SELECT * FROM check_pg_nested_plan('nested_col', 'facts_c_n', 'Seq Scan', $$
  SELECT split_part(r.key, '_', 1), count(*) FROM facts_c_n f
  JOIN dim_b_n b ON b.c_id = f.c_id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND b.tag = 'rare'
    AND f.entity_id IN (SELECT entity_id FROM dim_a_n WHERE cluster_id = 99)
    AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1
$$);
SELECT * FROM check_pg_nested_plan('nested_tbl', 'facts_t_n', 'Seq Scan', $$
  SELECT split_part(r.key, '_', 1), count(*) FROM facts_t_n f
  JOIN dim_b_n b ON b.c_id = f.c_id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND b.tag = 'rare'
    AND f.entity_id IN (SELECT entity_id FROM dim_a_n WHERE cluster_id = 99)
    AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1
$$);
ROLLBACK TO SAVEPOINT sp_nested_explain;

SELECT id, parity_ok, why_used, why_slug, outcome FROM check_case('4B-1A_nested_nestloop_col', $$
  SELECT split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM facts_c_n f
  JOIN dim_b_n b ON b.c_id = f.c_id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND b.tag = 'rare'
    AND f.entity_id IN (SELECT entity_id FROM dim_a_n WHERE cluster_id = 99)
    AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1
$$);

SELECT id, parity_ok, why_used, why_slug, outcome FROM check_case('4B-1A_nested_nestloop_tbl', $$
  SELECT split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM facts_t_n f
  JOIN dim_b_n b ON b.c_id = f.c_id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND b.tag = 'rare'
    AND f.entity_id IN (SELECT entity_id FROM dim_a_n WHERE cluster_id = 99)
    AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1
$$);

-- Soundness (cut_param nmain): HashJoin(dim_b, dim_a) outer with unindexed b.c_id = f.c_id join filter
-- (sh->nmain = 0 for ordinary joins; cut_param must inspect all sh->nd dims, not 0 iterations).
CREATE TABLE dim_a_hj (id int PRIMARY KEY, cluster_id int NOT NULL, entity_id int NOT NULL);
CREATE TABLE dim_b_hj (id int PRIMARY KEY, a_id int NOT NULL, c_id int NOT NULL, tag text NOT NULL);
INSERT INTO dim_a_hj SELECT g, CASE WHEN g <= 8 THEN 99 ELSE 1 END, g FROM generate_series(1, 1000) g;
INSERT INTO dim_b_hj SELECT g, 1 + (g % 1000), 2, CASE WHEN g % 10 = 0 THEN 'rare' ELSE 'common' END FROM generate_series(1, 2000) g;
ANALYZE dim_a_hj, dim_b_hj;

SAVEPOINT sp_hj_explain;
SELECT * FROM check_pg_nested_plan('hj_col', 'facts_c_n', 'Hash Join', $$
  SELECT split_part(r.key, '_', 1), count(*) FROM facts_c_n f
  JOIN dim_a_hj a ON a.entity_id = f.entity_id
  JOIN dim_b_hj b ON b.a_id = a.id AND b.c_id = f.c_id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND a.cluster_id = 99 AND b.tag = 'rare'
    AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1
$$);
SELECT * FROM check_pg_nested_plan('hj_tbl', 'facts_t_n', 'Hash Join', $$
  SELECT split_part(r.key, '_', 1), count(*) FROM facts_t_n f
  JOIN dim_a_hj a ON a.entity_id = f.entity_id
  JOIN dim_b_hj b ON b.a_id = a.id AND b.c_id = f.c_id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND a.cluster_id = 99 AND b.tag = 'rare'
    AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1
$$);
ROLLBACK TO SAVEPOINT sp_hj_explain;

SELECT id, parity_ok, why_used, why_slug, outcome FROM check_case('4B-1A_hashjoin_outer_col', $$
  SELECT split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM facts_c_n f
  JOIN dim_a_hj a ON a.entity_id = f.entity_id
  JOIN dim_b_hj b ON b.a_id = a.id AND b.c_id = f.c_id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND a.cluster_id = 99 AND b.tag = 'rare'
    AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1
$$);

SELECT id, parity_ok, why_used, why_slug, outcome FROM check_case('4B-1A_hashjoin_outer_tbl', $$
  SELECT split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM facts_t_n f
  JOIN dim_a_hj a ON a.entity_id = f.entity_id
  JOIN dim_b_hj b ON b.a_id = a.id AND b.c_id = f.c_id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND a.cluster_id = 99 AND b.tag = 'rare'
    AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1
$$);

-- Composite-key partial index enforcing only 1 of 2 join keys (entity_id, NOT c_id): must refuse single:join
SAVEPOINT sp_part1;
DROP INDEX facts_c_n_btree, facts_t_n_btree;
CREATE INDEX facts_c_n_part1 ON facts_c_n (entity_id) WHERE deleted_at IS NULL;
CREATE INDEX facts_t_n_part1 ON facts_t_n (entity_id) WHERE deleted_at IS NULL;
CREATE TABLE dim_k1 (entity_id int NOT NULL, c_id int NOT NULL, tag text NOT NULL);
INSERT INTO dim_k1 SELECT g, 2, CASE WHEN g <= 4 THEN 'rare' ELSE 'common' END FROM generate_series(1, 1000) g;
ANALYZE dim_k1, facts_c_n, facts_t_n;

SELECT id, parity_ok, why_used, why_slug, outcome FROM check_case('4B-1A_part1_outside_c_col', $$
  SELECT split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM facts_c_n f
  JOIN dim_k1 k ON k.entity_id = f.entity_id AND k.c_id = f.c_id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND k.tag = 'rare' AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1
$$);
SELECT id, parity_ok, why_used, why_slug, outcome FROM check_case('4B-1A_part1_outside_c_tbl', $$
  SELECT split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM facts_t_n f
  JOIN dim_k1 k ON k.entity_id = f.entity_id AND k.c_id = f.c_id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND k.tag = 'rare' AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1
$$);

UPDATE facts_c_n SET doc = '{"overall":"bad_num"}'::jsonb
WHERE id = (SELECT id FROM facts_c_n WHERE entity_id = 2 AND c_id = 2 LIMIT 1);
UPDATE facts_t_n SET doc = '{"overall":"bad_num"}'::jsonb
WHERE id = (SELECT id FROM facts_t_n WHERE entity_id = 2 AND c_id = 2 LIMIT 1);

SELECT id, parity_ok, why_used, why_slug, outcome FROM check_case('4B-1A_part1_inside_c_col', $$
  SELECT split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM facts_c_n f
  JOIN dim_k1 k ON k.entity_id = f.entity_id AND k.c_id = f.c_id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND k.tag = 'rare' AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1
$$);
SELECT id, parity_ok, why_used, why_slug, outcome FROM check_case('4B-1A_part1_inside_c_tbl', $$
  SELECT split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM facts_t_n f
  JOIN dim_k1 k ON k.entity_id = f.entity_id AND k.c_id = f.c_id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND k.tag = 'rare' AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1
$$);
ROLLBACK TO SAVEPOINT sp_part1;

-- LEFT JOIN outer feeding parameterized scan of facts: must NOT silently suppress 22P02
SELECT id, parity_ok, why_used, outcome FROM check_case('4B-1A_left_outer_col', $$
  SELECT a.id AS aid, split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM dim_a_hj a
  LEFT JOIN facts_c_n f ON f.entity_id = a.entity_id AND f.deleted_at IS NULL AND (f.doc->>'overall')::float8 = 10
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE a.cluster_id = 99
  GROUP BY 1, 2
$$);
SELECT id, parity_ok, why_used, outcome FROM check_case('4B-1A_left_outer_tbl', $$
  SELECT a.id AS aid, split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM dim_a_hj a
  LEFT JOIN facts_t_n f ON f.entity_id = a.entity_id AND f.deleted_at IS NULL AND (f.doc->>'overall')::float8 = 10
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE a.cluster_id = 99
  GROUP BY 1, 2
$$);
SELECT id, parity_ok, why_used, why_slug, outcome FROM check_case('4B-1A_left_dim_outer_col', $$
  SELECT coalesce(b.tag, 'none') AS tag, split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM dim_a_hj a
  LEFT JOIN dim_b_hj b ON b.a_id = a.id AND b.tag = 'rare'
  JOIN facts_c_n f ON f.entity_id = a.entity_id AND (b.c_id IS NULL OR b.c_id = f.c_id)
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND a.cluster_id = 99 AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1, 2
$$);
SELECT id, parity_ok, why_used, why_slug, outcome FROM check_case('4B-1A_left_dim_outer_tbl', $$
  SELECT coalesce(b.tag, 'none') AS tag, split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM dim_a_hj a
  LEFT JOIN dim_b_hj b ON b.a_id = a.id AND b.tag = 'rare'
  JOIN facts_t_n f ON f.entity_id = a.entity_id AND (b.c_id IS NULL OR b.c_id = f.c_id)
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND a.cluster_id = 99 AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1, 2
$$);
ROLLBACK TO SAVEPOINT sp_nested_nest;

-- Composite-key partial index covering BOTH join keys (entity_id, c_id) WHERE deleted_at IS NULL:
-- Sift Aggregate is used with exact PG parity (outside-cut OK and inside-cut 22P02) on sift_col and sift_table.
SAVEPOINT sp_comp_partial_2of2;
CREATE TABLE dim_k2 (entity_id int NOT NULL, c_id int NOT NULL, tag text NOT NULL);
CREATE TABLE facts_kc (
  id int PRIMARY KEY, entity_id int NOT NULL, c_id int NOT NULL, deleted_at timestamptz, doc jsonb
) WITH (fillfactor = 40);
CREATE TABLE facts_kt (
  id int PRIMARY KEY, entity_id int NOT NULL, c_id int NOT NULL, deleted_at timestamptz, doc jsonb
) USING sift_table;
SELECT sift.table_set_paths('facts_kt', 'doc', 'doc.* float8');
INSERT INTO dim_k2 SELECT g, 2, CASE WHEN g <= 10 THEN 'mid' ELSE 'common' END FROM generate_series(1, 500) g;
INSERT INTO facts_kc
SELECT g, 1 + (g % 500), 1 + ((g / 500) % 2), NULL,
       jsonb_build_object('overall', CASE WHEN g % 5 = 0 THEN 10 ELSE 7 END, 'metric_a', 8)
FROM generate_series(1, 20000) g;
INSERT INTO facts_kt SELECT * FROM facts_kc;
CREATE INDEX facts_kc_col ON facts_kc USING sift_col (id, entity_id, c_id, deleted_at, doc)
  WITH (key_order = 'entity_id', paths = 'doc.* float8');
CREATE INDEX facts_kc_part2 ON facts_kc (entity_id, c_id) WHERE deleted_at IS NULL;
CREATE INDEX facts_kt_part2 ON facts_kt (entity_id, c_id) WHERE deleted_at IS NULL;
DO $$ BEGIN PERFORM sift.table_maintain('facts_kt'); END $$;
ANALYZE dim_k2, facts_kc, facts_kt;

UPDATE facts_kc SET doc = '{"overall":"bad_num"}'::jsonb
WHERE id = (SELECT id FROM facts_kc WHERE entity_id = 1 AND c_id = 1 LIMIT 1);
UPDATE facts_kt SET doc = '{"overall":"bad_num"}'::jsonb
WHERE id = (SELECT id FROM facts_kt WHERE entity_id = 1 AND c_id = 1 LIMIT 1);

SELECT id, parity_ok, why_used, why_slug, outcome FROM check_case('4B-1A_part2_outside_c_col', $$
  SELECT split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM facts_kc f
  JOIN dim_k2 k ON k.entity_id = f.entity_id AND k.c_id = f.c_id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND k.tag = 'mid' AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1
$$);
SELECT id, parity_ok, why_used, why_slug, outcome FROM check_case('4B-1A_part2_outside_c_tbl', $$
  SELECT split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM facts_kt f
  JOIN dim_k2 k ON k.entity_id = f.entity_id AND k.c_id = f.c_id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND k.tag = 'mid' AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1
$$);

UPDATE facts_kc SET doc = '{"overall":"bad_num"}'::jsonb
WHERE id = (SELECT id FROM facts_kc WHERE entity_id = 1 AND c_id = 2 LIMIT 1);
UPDATE facts_kt SET doc = '{"overall":"bad_num"}'::jsonb
WHERE id = (SELECT id FROM facts_kt WHERE entity_id = 1 AND c_id = 2 LIMIT 1);

SELECT id, parity_ok, why_used, why_slug, outcome FROM check_case('4B-1A_part2_inside_c_col', $$
  SELECT split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM facts_kc f
  JOIN dim_k2 k ON k.entity_id = f.entity_id AND k.c_id = f.c_id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND k.tag = 'mid' AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1
$$);
SELECT id, parity_ok, why_used, why_slug, outcome FROM check_case('4B-1A_part2_inside_c_tbl', $$
  SELECT split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM facts_kt f
  JOIN dim_k2 k ON k.entity_id = f.entity_id AND k.c_id = f.c_id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND k.tag = 'mid' AND (f.doc->>'overall')::float8 = 10
  GROUP BY 1
$$);
ROLLBACK TO SAVEPOINT sp_comp_partial_2of2;

-- Soundness 1: malformed JSONB float8 OUTSIDE cluster 99 MUST NOT raise (matches PG) and uses facts_col
UPDATE facts SET doc = '{"overall":"bad_num","metric_a":8}'::jsonb WHERE id = 4;
SELECT * FROM check_case('4B-1_sound_outside_cut', $$
  WITH periods AS (
    SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2026-06-30', '[]'))) AS p(period, range)
  )
  SELECT p.period, split_part(r.key, '_', 1) AS cat,
         round(avg((r.value #>> '{}')::float8)::numeric, 4) AS val
  FROM facts f
  JOIN periods p ON f.event_date <@ p.range
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (99))
    AND ((f.doc ->> 'overall')::float8 = 10)
  GROUP BY p.period, split_part(r.key, '_', 1)
$$);

-- Soundness 1b: 4B-1B with bad JSONB inside cluster 1 and empty items.entries (LEFT raises 22P02, CROSS does not)
UPDATE facts SET doc = '{"overall":"bad_num","metric_a":8}'::jsonb, items = '{"entries":[]}'::jsonb
WHERE id = (SELECT id FROM facts WHERE deleted_at IS NULL AND entity_id = 2 AND event_date >= '2025-07-01' AND event_date <= '2026-06-30' LIMIT 1);

SELECT * FROM check_case('4B-1B_sound_empty_left_err', $$
  SELECT f.id, f.entity_id, e.kind,
         max((f.doc ->> 'overall')::float8) AS doc_val,
         avg(o.score) AS item_val
  FROM facts f
  JOIN entities e ON e.id = f.entity_id
  LEFT JOIN LATERAL (
    SELECT cat, sub, pol, score
    FROM jsonb_to_recordset(f.items -> 'entries') AS o(cat text, sub text, pol text, score float8)
    WHERE o.score IS NOT NULL
  ) o ON true
  WHERE f.deleted_at IS NULL
    AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
  GROUP BY f.id, f.entity_id, e.kind
$$);

SELECT * FROM check_case('4B-1B_sound_empty_cross_ok', $$
  SELECT f.id, f.entity_id, e.kind,
         max((f.doc ->> 'overall')::float8) AS doc_val,
         avg(o.score) AS item_val
  FROM facts f
  JOIN entities e ON e.id = f.entity_id
  CROSS JOIN LATERAL (
    SELECT cat, sub, pol, score
    FROM jsonb_to_recordset(f.items -> 'entries') AS o(cat text, sub text, pol text, score float8)
    WHERE o.score IS NOT NULL
  ) o
  WHERE f.deleted_at IS NULL
    AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
  GROUP BY f.id, f.entity_id, e.kind
$$);

-- Soundness 2: malformed JSONB float8 INSIDE cluster 99 MUST raise 22P02 identically to PG
UPDATE facts SET doc = '{"overall":"bad_num","metric_a":8}'::jsonb
WHERE id = (SELECT id FROM facts WHERE deleted_at IS NULL AND entity_id = 1 LIMIT 1);

SELECT * FROM check_case('4B-1_sound_inside_cut_err', $$
  SELECT count(*)
  FROM facts f
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND f.event_date >= '2024-07-01' AND f.event_date <= '2026-06-30'
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (99))
    AND ((f.doc ->> 'overall')::float8 = 10)
$$);

SAVEPOINT sp_inside;
SET LOCAL max_parallel_workers_per_gather = 2;
SET LOCAL parallel_setup_cost = 0;
SET LOCAL min_parallel_table_scan_size = 0;
SET LOCAL parallel_tuple_cost = 150;
SET LOCAL random_page_cost = 4;
SET LOCAL enable_indexscan = off;
SELECT * FROM check_case('4B-1A_superset_inside_err', $$
  WITH periods AS (
    SELECT * FROM (VALUES
      ('cur',  daterange('2025-07-01', '2026-06-30', '[]')),
      ('prev', daterange('2024-07-01', '2025-06-30', '[]'))
    ) AS p(period, range)
  )
  SELECT p.period, e.kind, split_part(r.key, '_', 1) AS cat,
         round(avg((r.value #>> '{}')::float8)::numeric, 4) AS val,
         count(DISTINCT f.id) AS n
  FROM facts f
  JOIN entities e ON e.id = f.entity_id
  JOIN periods p ON f.event_date <@ p.range
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
    AND ((f.doc ->> 'overall')::float8 = 10)
  GROUP BY p.period, e.kind, split_part(r.key, '_', 1)
$$);
ROLLBACK TO SAVEPOINT sp_inside;

-- Format 1 parity (outside cut, inside cut, and aggregate cast)
UPDATE facts_f1 SET doc = '{"overall":"bad_num","metric_a":8}'::jsonb WHERE id = 4;
SELECT * FROM check_f1_parity('f1_outside_cut', $$
  WITH periods AS (
    SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2026-06-30', '[]'))) AS p(period, range)
  )
  SELECT p.period, split_part(r.key, '_', 1) AS cat, round(avg((r.value #>> '{}')::float8)::numeric, 4) AS val
  FROM facts_f1 f
  JOIN periods p ON f.event_date <@ p.range
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (99))
    AND ((f.doc ->> 'overall')::float8 = 10)
  GROUP BY p.period, split_part(r.key, '_', 1)
$$);
SELECT * FROM check_f1_parity('f1_agg_cast_left_lat', $$
  SELECT f.id, f.entity_id, e.kind,
         round(max((f.doc ->> 'overall')::float8)::numeric, 4) AS doc_val,
         round(avg(o.score)::numeric, 4) AS item_val
  FROM facts_f1 f
  JOIN entities e ON e.id = f.entity_id
  LEFT JOIN LATERAL (
    SELECT cat, sub, pol, score
    FROM jsonb_to_recordset(f.items -> 'entries') AS o(cat text, sub text, pol text, score float8)
    WHERE o.score IS NOT NULL
  ) o ON true
  WHERE f.deleted_at IS NULL AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
  GROUP BY f.id, f.entity_id, e.kind
$$);
UPDATE facts_f1 SET doc = '{"overall":"bad_num","metric_a":8}'::jsonb
WHERE id = (SELECT id FROM facts_f1 WHERE deleted_at IS NULL AND entity_id = 1 LIMIT 1);
SELECT * FROM check_f1_parity('f1_inside_cut_err', $$
  SELECT count(*)
  FROM facts_f1 f
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL AND f.event_date >= '2024-07-01' AND f.event_date <= '2026-06-30'
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (99))
    AND ((f.doc ->> 'overall')::float8 = 10)
$$);

ROLLBACK;
