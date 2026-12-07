-- Track 4B-2: sift_agg_tests_bool_qual() must not hijack non-flag OR-of-ANDs (or non-flag ORs)
-- into SiftClause indexqual, and sift_agg_unnest_where() must record AGG_REFUSE_WHERE when it
-- refuses rather than letting a smaller dim's journal index overwrite the refusal.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.agg_force = off;

CREATE TABLE entities (
  id   int PRIMARY KEY,
  kind text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE entity_clusters (
  cluster_id int NOT NULL,
  entity_id  int NOT NULL,
  deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE INDEX entity_clusters_active ON entity_clusters (entity_id, cluster_id) WHERE deleted_at IS NULL;
-- 2-column journal sift_col without deleted_at (reproduces stale refusal masking when facts fails silently)
CREATE INDEX entity_clusters_journal_col ON entity_clusters USING sift_col (entity_id, cluster_id);

CREATE TABLE facts (
  id          int PRIMARY KEY,
  entity_id   int NOT NULL,
  src_id      int NOT NULL,
  event_date  date NOT NULL,
  deleted_at  timestamptz,
  doc         jsonb,
  notes       jsonb,
  items       jsonb
) WITH (fillfactor = 40, autovacuum_enabled = false);

INSERT INTO entities
SELECT g, CASE WHEN g % 2 = 0 THEN 'type_a' ELSE 'type_b' END
FROM generate_series(1, 50) g;

INSERT INTO entity_clusters SELECT 1, g, NULL FROM generate_series(1, 10) g;
INSERT INTO entity_clusters SELECT 2 + (g % 10), g, NULL FROM generate_series(11, 50) g;

INSERT INTO facts
SELECT
  g,
  1 + (g % 50),
  1 + (g % 3),
  DATE '2024-07-01' + ((g * 7) % 720),
  CASE WHEN g % 53 = 0 THEN TIMESTAMPTZ '2026-01-01 00:00:00+00' ELSE NULL END,
  jsonb_build_object(
    'overall', CASE WHEN g % 5 = 0 THEN 10 ELSE 6 + (g % 5) END,
    'metric_a', 7 + (g % 4),
    'metric_a_sub', 8
  ),
  CASE WHEN g % 3 = 0
       THEN '[{"kind":"m","body":"ok"},{"kind":"u","body":"hi"}]'::jsonb
       ELSE '[{"kind":"u","body":"hi"}]'::jsonb END,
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

CREATE INDEX facts_col ON facts USING sift_col (
  id, entity_id, src_id, event_date, deleted_at, doc, notes, items
) WITH (
  key_order = 'entity_id, event_date',
  paths = 'doc.* float8, notes[]{kind text}, items.lang astext, items.entries[]{cat astext, sub astext, pol astext, score float8}',
  buckets = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]'
);
CREATE INDEX facts_btree ON facts (entity_id, event_date, deleted_at);
VACUUM ANALYZE entities, entity_clusters, facts;

CREATE FUNCTION check_4b2(case_id text, sql_text text, require_sift boolean DEFAULT true)
RETURNS TABLE(
  id text,
  plan_ok boolean,
  parity_ok boolean
) LANGUAGE plpgsql AS $$
DECLARE
  is_f2     boolean := (sift._test_index_format('facts_col') = 2);
  plan_json jsonb;
  pg_res    jsonb;
  sift_res  jsonb;
  has_facts boolean;
  has_bad   boolean;
BEGIN
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE format('SELECT coalesce(jsonb_agg(t ORDER BY t::text), ''[]''::jsonb) FROM (%s) t', sql_text) INTO pg_res;

  PERFORM set_config('sift.enable_agg', 'on', true);
  EXECUTE format('EXPLAIN (FORMAT JSON) %s', sql_text) INTO plan_json;
  EXECUTE format('SELECT coalesce(jsonb_agg(t ORDER BY t::text), ''[]''::jsonb) FROM (%s) t', sql_text) INTO sift_res;

  WITH RECURSIVE nodes(n) AS (
    SELECT plan_json->0->'Plan'
    UNION ALL
    SELECT elem FROM nodes, jsonb_array_elements(coalesce(n->'Plans', '[]'::jsonb)) elem
  )
  SELECT
    coalesce(bool_or(n->>'Custom Plan Provider' = 'Sift Aggregate' AND n->>'Index' = 'facts_col'), false),
    coalesce(bool_or(
      (n->>'Relation Name' = 'facts' AND coalesce(n->>'Custom Plan Provider', '') <> 'Sift Aggregate')
      OR (n->>'Custom Plan Provider' = 'Sift Aggregate' AND n->>'Index' = 'entity_clusters_journal_col')
    ), false)
  INTO has_facts, has_bad
  FROM nodes;

  id        := case_id;
  parity_ok := (pg_res IS NOT DISTINCT FROM sift_res);
  plan_ok   := CASE WHEN is_f2 AND require_sift THEN (has_facts AND NOT has_bad) ELSE true END;
  RETURN NEXT;
END;
$$;

-- 4B-2A: jsonb_path_exists(notes, ...) + OR-of-ANDs date range + periods + jsonb_each
SELECT * FROM check_4b2('4B-2A_path_exists_or_dates', $$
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
    AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "m")')
  GROUP BY p.period, split_part(r.key, '_', 1)
$$);

-- 4B-2B: EXISTS(jsonb_to_recordset pol='neg') + OR-of-ANDs date range + periods + jsonb_each
SELECT * FROM check_4b2('4B-2B_exists_pol_or_dates', $$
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
    AND EXISTS (
      SELECT 1 FROM LATERAL (
        SELECT cat AS src_cat, sub AS src_sub, pol, score
        FROM jsonb_to_recordset(f.items -> 'entries') AS o(cat text, sub text, pol text, score float8)
        WHERE o.score IS NOT NULL
      ) o WHERE o.pol = 'neg'
    )
  GROUP BY p.period, split_part(r.key, '_', 1)
$$);

-- Positive edge cases: an OR (and IS TRUE over AND/OR) that genuinely references a test flag must still use Sift Aggregate
SELECT * FROM check_4b2('or_flag_path_exists', $$
  SELECT split_part(r.key, '_', 1) AS cat,
         round(avg((r.value #>> '{}')::float8)::numeric, 4) AS val,
         count(DISTINCT f.id) AS n
  FROM facts f
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
    AND (jsonb_path_exists(f.notes, '$[*] ? (@.kind == "m")') OR f.src_id = 1)
  GROUP BY split_part(r.key, '_', 1)
$$);

SELECT * FROM check_4b2('or_flag_contains', $$
  SELECT split_part(r.key, '_', 1) AS cat,
         round(avg((r.value #>> '{}')::float8)::numeric, 4) AS val,
         count(DISTINCT f.id) AS n
  FROM facts f
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
    AND (f.notes @> '[{"kind": "m"}]'::jsonb OR f.src_id = 1)
  GROUP BY split_part(r.key, '_', 1)
$$);

SELECT * FROM check_4b2('or_flag_multi_arm', $$
  SELECT split_part(r.key, '_', 1) AS cat,
         count(DISTINCT f.id) AS n
  FROM facts f
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
    AND (jsonb_path_exists(f.notes, '$[*] ? (@.kind == "m")') OR f.src_id = 1 OR f.src_id = 2)
  GROUP BY split_part(r.key, '_', 1)
$$);

-- Flat OR without test flags beside a test filter also routes cleanly to vqual
SELECT * FROM check_4b2('flat_or_nonflag_beside_test', $$
  SELECT split_part(r.key, '_', 1) AS cat,
         count(DISTINCT f.id) AS n
  FROM facts f
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND (f.src_id = 1 OR f.src_id = 3)
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
    AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "m")')
  GROUP BY split_part(r.key, '_', 1)
$$);

-- Negative edge cases: nested AND inside OR with a test flag, and unnest_where() refusal
-- (exact PG parity, and explain_why() records facts's where refusal rather than entity_clusters's deleted_at)
SELECT * FROM check_4b2('nested_and_in_or_parity', $$
  SELECT split_part(r.key, '_', 1) AS cat, count(DISTINCT f.id) AS n
  FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND ((jsonb_path_exists(f.notes, '$[*] ? (@.kind == "m")') AND f.src_id = 1) OR f.src_id = 2)
  GROUP BY split_part(r.key, '_', 1)
$$, false);

SELECT CASE WHEN sift._test_index_format('facts_col') = 2 THEN (
  SELECT arm = 'single' AND NOT used AND slug = 'where'
     AND coalesce(reason, '') NOT LIKE '%deleted_at%'
  FROM (
    SELECT string_agg(format('f.id = %s', g), ' OR ') AS big_or FROM generate_series(1, 70) g
  ) s,
  LATERAL sift.explain_why(format($$
    SELECT split_part(r.key, '_', 1) AS cat, count(DISTINCT f.id) AS n
    FROM facts f
    CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
    WHERE f.deleted_at IS NULL
      AND (jsonb_path_exists(f.notes, '$[*] ? (@.kind == "m")') OR %s)
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
    GROUP BY split_part(r.key, '_', 1)
  $$, s.big_or))
  WHERE arm = 'single'
) ELSE true END AS unnest_where_no_stale_dim_masking;

DROP FUNCTION check_4b2(text, text, boolean);
DROP TABLE facts, entity_clusters, entities;
DROP EXTENSION pg_sift_test, pg_sift;
