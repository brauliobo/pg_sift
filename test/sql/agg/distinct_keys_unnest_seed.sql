-- Track 4C / Worker 1: UPPERREL_DISTINCT (sift_keys) seeds unnest/path/exists tests
-- when extra == NULL (js->topk == 0), unlocking keyed_dim + jsonb_path_exists in 4C-1a / 4C-1b
-- plus NULL/empty/non-array/negated/raising soundness edge cases.
BEGIN;

SET LOCAL client_min_messages = warning;
SET LOCAL work_mem = '512kB';
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL jit = off;
SET LOCAL sift.agg_force = off;

CREATE TEMP TABLE entities (
  id int PRIMARY KEY,
  kind text NOT NULL
);
INSERT INTO entities (id, kind)
SELECT g, CASE WHEN g % 2 = 0 THEN 'kind_a' ELSE 'kind_b' END
FROM generate_series(1, 20) g;

CREATE TEMP TABLE entity_clusters (
  cluster_id int NOT NULL,
  entity_id int NOT NULL,
  deleted_at timestamp
);
INSERT INTO entity_clusters (cluster_id, entity_id, deleted_at)
SELECT 100, g, NULL::timestamp FROM generate_series(1, 8) g
UNION ALL
SELECT 200, g, NULL::timestamp FROM generate_series(9, 20) g;
CREATE INDEX entity_clusters_idx
  ON entity_clusters (cluster_id, entity_id) WHERE deleted_at IS NULL;

CREATE TEMP TABLE label_maps (
  id int PRIMARY KEY,
  scope_ids int[],
  entity_kind text NOT NULL,
  cat text NOT NULL,
  sub text NOT NULL,
  mapped_cat text,
  mapped_sub text
);
INSERT INTO label_maps (id, scope_ids, entity_kind, cat, sub, mapped_cat, mapped_sub)
VALUES
  (1, '{}'::int[], 'kind_a', 'raw_a', 'raw_s1', 'cat_a', 'sub_1'),
  (2, '{}'::int[], 'kind_a', 'raw_b', 'raw_s2', 'cat_b', 'sub_2'),
  (3, '{}'::int[], 'kind_b', 'raw_a', 'raw_s1', 'cat_a', 'sub_1'),
  (4, '{}'::int[], 'kind_b', 'raw_b', 'raw_s2', 'cat_b', 'sub_2');
-- Pad table so full scan exceeds sift_agg_star_budget under work_mem = 512kB, forcing keyed_dim.
INSERT INTO label_maps (id, scope_ids, entity_kind, cat, sub, mapped_cat, mapped_sub)
SELECT
  10 + g,
  '{}'::int[],
  CASE WHEN g % 2 = 0 THEN 'kind_a' ELSE 'kind_b' END,
  'pad_c_' || (g % 200),
  'pad_s_' || g,
  'cat_pad_' || (g % 50),
  'sub_pad_' || (g % 50)
FROM generate_series(1, 12000) g;
CREATE UNIQUE INDEX label_maps_uniq
  ON label_maps (COALESCE(scope_ids, '{}'::int[]), entity_kind, cat, sub);

CREATE TEMP TABLE facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamp,
  doc jsonb NOT NULL,
  notes jsonb,
  items jsonb
);
INSERT INTO facts (id, entity_id, event_date, deleted_at, doc, notes, items)
SELECT
  g,
  1 + (g % 20),
  CASE WHEN g % 2 = 0
       THEN DATE '2025-07-01' + (g % 300)
       ELSE DATE '2024-07-01' + (g % 300) END,
  CASE WHEN g % 50 = 0 THEN TIMESTAMP '2025-08-01 00:00:00' ELSE NULL END,
  jsonb_build_object(
    'm1', (5.0 + (g % 5))::float8,
    'm2', (4.0 + (g % 6))::float8
  ),
  CASE WHEN g % 3 = 0
       THEN jsonb_build_array(jsonb_build_object('type', 'mgr', 'body', 'ok'))
       ELSE '[]'::jsonb END,
  CASE WHEN g % 4 = 0 THEN
    jsonb_build_object(
      'mapped', '1',
      'entries', jsonb_build_array(
        jsonb_build_object('cat', 'cat_a', 'sub', 'sub_1',
                           'pol', CASE WHEN g % 2 = 0 THEN 'pos' ELSE 'neg' END,
                           'score', (6.0 + (g % 4))::float8),
        jsonb_build_object('cat', 'cat_b', 'sub', 'sub_2',
                           'pol', 'neu',
                           'score', (5.0 + (g % 3))::float8)
      )
    )
  ELSE
    jsonb_build_object(
      'entries', jsonb_build_array(
        jsonb_build_object('cat', CASE WHEN g % 5 = 0 THEN 'raw_a' ELSE 'raw_b' END,
                           'sub', CASE WHEN g % 5 = 0 THEN 'raw_s1' ELSE 'raw_s2' END,
                           'pol', CASE WHEN g % 2 = 0 THEN 'pos' ELSE 'neg' END,
                           'score', (7.0 + (g % 3))::float8)
      )
    )
  END
FROM generate_series(1, 2000) g;

-- Edge rows: NULL / JSON null / non-array notes and NULL / empty items
INSERT INTO facts (id, entity_id, event_date, deleted_at, doc, notes, items)
VALUES
  (2001, 1, DATE '2025-07-10', NULL, '{"m1":6.0}', NULL, '{"entries":[{"cat":"raw_a","sub":"raw_s1","pol":"pos","score":7.0}]}'::jsonb),
  (2002, 2, DATE '2025-07-11', NULL, '{"m1":6.0}', 'null'::jsonb, '{"entries":[{"cat":"raw_a","sub":"raw_s1","pol":"pos","score":7.0}]}'::jsonb),
  (2003, 3, DATE '2025-07-12', NULL, '{"m1":6.0}', '{}'::jsonb, '{"entries":[{"cat":"raw_a","sub":"raw_s1","pol":"pos","score":7.0}]}'::jsonb),
  (2004, 4, DATE '2025-07-13', NULL, '{"m1":6.0}', '[{"type":"mgr"}]'::jsonb, NULL),
  (2005, 5, DATE '2025-07-14', NULL, '{"m1":6.0}', '[{"type":"mgr"}]'::jsonb, '{"entries":[]}'::jsonb);

CREATE INDEX facts_btree ON facts (entity_id, event_date, deleted_at);
CREATE INDEX facts_sift_col ON facts
  USING sift_col (id, entity_id, event_date, deleted_at, doc, notes, items)
  WITH (
    key_order = 'entity_id, event_date',
    paths = 'doc.* float8, notes[]{type text}, items.mapped astext, items.entries[]{cat astext, sub astext, pol astext, score float8}',
    buckets = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]'
  );

ANALYZE entities, entity_clusters, label_maps, facts;

CREATE FUNCTION pg_temp.check_case(
  case_name text,
  q text,
  min_sift_aggs int
) RETURNS TABLE(
  name text,
  sift_aggs int,
  bad_scans text,
  plan_ok bool,
  parity_ok bool
) LANGUAGE plpgsql AS $$
DECLARE
  plan_json jsonb;
  sift_rows jsonb;
  pg_rows jsonb;
  n_sift int;
  bad text;
BEGIN
  PERFORM set_config('sift.enable_agg', 'on', true);
  EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO plan_json;

  WITH RECURSIVE nodes(n) AS (
    SELECT plan_json->0->'Plan'
    UNION ALL
    SELECT elem
    FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
  )
  SELECT
    count(*) FILTER (WHERE n->>'Node Type' = 'Custom Scan'
                       AND n->>'Custom Plan Provider' = 'Sift Aggregate')::int,
    COALESCE(string_agg(DISTINCT (n->>'Node Type') || '(' || COALESCE(n->>'Relation Name', n->>'CTE Name', '?') || ')', ', ')
      FILTER (WHERE n->>'Node Type' IN ('Seq Scan', 'Bitmap Heap Scan', 'Index Scan', 'Index Only Scan', 'CTE Scan')
                AND COALESCE(n->>'Relation Name', n->>'CTE Name') IN ('facts', 'base_facts', 'mapped_rows')), '')
  INTO n_sift, bad
  FROM nodes;

  EXECUTE 'SELECT COALESCE(jsonb_agg(t), ''[]''::jsonb) FROM (' || q || ') t' INTO sift_rows;
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE 'SELECT COALESCE(jsonb_agg(t), ''[]''::jsonb) FROM (' || q || ') t' INTO pg_rows;
  PERFORM set_config('sift.enable_agg', 'on', true);

  RETURN QUERY SELECT
    case_name,
    n_sift,
    bad,
    (n_sift >= min_sift_aggs AND bad = ''),
    (sift_rows IS NOT DISTINCT FROM pg_rows);
END;
$$;

CREATE FUNCTION pg_temp.err_state(q text, sift_on bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  dummy jsonb;
BEGIN
  PERFORM set_config('sift.enable_agg', CASE WHEN sift_on THEN 'on' ELSE 'off' END, true);
  EXECUTE 'SELECT COALESCE(jsonb_agg(t), ''[]''::jsonb) FROM (' || q || ') t' INTO dummy;
  RETURN 'ok';
EXCEPTION WHEN OTHERS THEN
  RETURN SQLSTATE;
END;
$$;

-- Case 0 (control): keyed_dim without jsonb_path_exists
SELECT * FROM pg_temp.check_case(
  '4C-ctrl_keyed_dim',
  $q$
  WITH scoped_entities AS NOT MATERIALIZED (
    SELECT e.* FROM entities e
    WHERE e.id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.deleted_at IS NULL AND ec.cluster_id IN (100))
  ),
  periods AS (
    SELECT * FROM (VALUES
      ('p1', daterange('2025-07-01', '2026-06-30', '[]')),
      ('p0', daterange('2024-07-01', '2025-06-30', '[]'))
    ) AS p(period, rng)
  )
  SELECT p.period,
         CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat,
         CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_sub ELSE rm.mapped_sub END AS sub,
         round(avg(o.score)::numeric, 6) AS avg_score, count(f.id) AS cnt
  FROM facts f
  INNER JOIN periods p ON f.event_date <@ p.rng
  INNER JOIN scoped_entities e ON e.id = f.entity_id
  INNER JOIN LATERAL (
    SELECT cat AS src_cat, sub AS src_sub, pol, score
    FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text, pol text, score float)
    WHERE o.score IS NOT NULL
  ) o ON true
  LEFT JOIN LATERAL (
    SELECT lm.mapped_cat, lm.mapped_sub
    FROM label_maps lm
    WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[]
      AND lm.mapped_cat IS NOT NULL
      AND lm.entity_kind = e.kind
      AND lm.cat = o.src_cat
      AND lm.sub = o.src_sub
      AND NOT jsonb_exists(f.items, 'mapped')
    LIMIT 1
  ) rm ON true
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND (CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END) IS NOT NULL
  GROUP BY 1, 2, 3
  ORDER BY 1, 2, 3
  $q$, 2
)
UNION ALL
-- Case 1a (single-arm): keyed_dim WITH jsonb_path_exists(notes, ...)
SELECT * FROM pg_temp.check_case(
  '4C-1a_sift_keys_jpe',
  $q$
  WITH scoped_entities AS NOT MATERIALIZED (
    SELECT e.* FROM entities e
    WHERE e.id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.deleted_at IS NULL AND ec.cluster_id IN (100))
  ),
  periods AS (
    SELECT * FROM (VALUES
      ('p1', daterange('2025-07-01', '2026-06-30', '[]')),
      ('p0', daterange('2024-07-01', '2025-06-30', '[]'))
    ) AS p(period, rng)
  )
  SELECT p.period,
         CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat,
         CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_sub ELSE rm.mapped_sub END AS sub,
         round(avg(o.score)::numeric, 6) AS avg_score, count(f.id) AS cnt
  FROM facts f
  INNER JOIN periods p ON f.event_date <@ p.rng
  INNER JOIN scoped_entities e ON e.id = f.entity_id
  INNER JOIN LATERAL (
    SELECT cat AS src_cat, sub AS src_sub, pol, score
    FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text, pol text, score float)
    WHERE o.score IS NOT NULL
  ) o ON true
  LEFT JOIN LATERAL (
    SELECT lm.mapped_cat, lm.mapped_sub
    FROM label_maps lm
    WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[]
      AND lm.mapped_cat IS NOT NULL
      AND lm.entity_kind = e.kind
      AND lm.cat = o.src_cat
      AND lm.sub = o.src_sub
      AND NOT jsonb_exists(f.items, 'mapped')
    LIMIT 1
  ) rm ON true
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND jsonb_path_exists(f.notes, '$[*] ? (@.type == "mgr")')
    AND (CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END) IS NOT NULL
  GROUP BY 1, 2, 3
  ORDER BY 1, 2, 3
  $q$, 2
)
UNION ALL
-- Case 1b (3-arm CTE): 3 outer Sift Aggregates + 2 inner sift_keys all Sift Aggregate
SELECT * FROM pg_temp.check_case(
  '4C-1b_3arm_sift_keys_jpe',
  $q$
  WITH scoped_entities AS NOT MATERIALIZED (
    SELECT e.* FROM entities e
    WHERE e.id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.deleted_at IS NULL AND ec.cluster_id IN (100))
  ),
  periods AS (
    SELECT * FROM (VALUES
      ('p1', daterange('2025-07-01', '2026-06-30', '[]')),
      ('p0', daterange('2024-07-01', '2025-06-30', '[]'))
    ) AS p(period, rng)
  ),
  base_facts AS (
    SELECT f.*, p.period AS bucket_period, e.kind AS entity_kind
    FROM facts f
    INNER JOIN periods p ON f.event_date <@ p.rng
    INNER JOIN scoped_entities e ON e.id = f.entity_id
    WHERE f.deleted_at IS NULL
      AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
        OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
      AND jsonb_path_exists(f.notes, '$[*] ? (@.type == "mgr")')
  ),
  mapped_rows AS MATERIALIZED (
    SELECT bf.id, bf.entity_id, bf.bucket_period, mo.cat, mo.sub, mo.pol, mo.score
    FROM base_facts bf
    INNER JOIN LATERAL (
      SELECT
        CASE WHEN jsonb_exists(bf.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat,
        CASE WHEN jsonb_exists(bf.items, 'mapped') THEN o.src_sub ELSE rm.mapped_sub END AS sub,
        o.pol, o.score
      FROM LATERAL (
        SELECT cat AS src_cat, sub AS src_sub, pol, score
        FROM jsonb_to_recordset(bf.items['entries']) AS o(cat text, sub text, pol text, score float)
        WHERE o.score IS NOT NULL
      ) o
      LEFT JOIN LATERAL (
        SELECT lm.mapped_cat, lm.mapped_sub
        FROM label_maps lm
        WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[]
          AND lm.mapped_cat IS NOT NULL
          AND lm.entity_kind = bf.entity_kind
          AND lm.cat = o.src_cat
          AND lm.sub = o.src_sub
          AND NOT jsonb_exists(bf.items, 'mapped')
        LIMIT 1
      ) rm ON true
    ) mo ON true
    WHERE mo.cat IS NOT NULL
  ),
  arms AS (
    SELECT id, entity_id, bucket_period, cat, sub, round(avg(score)::numeric, 6) AS score, count(id) AS cnt
    FROM mapped_rows GROUP BY id, entity_id, bucket_period, cat, sub
    UNION ALL
    SELECT id, entity_id, bucket_period, cat, NULL::text AS sub, round(avg(score)::numeric, 6) AS score, count(id) AS cnt
    FROM mapped_rows GROUP BY id, entity_id, bucket_period, cat
    UNION ALL
    SELECT bf.id, bf.entity_id, bf.bucket_period, NULL::text AS cat, NULL::text AS sub, round(avg(o.score)::numeric, 6) AS score, count(bf.id) AS cnt
    FROM base_facts bf
    INNER JOIN LATERAL (
      SELECT pol, score FROM jsonb_to_recordset(bf.items['entries']) AS o(cat text, sub text, pol text, score float)
      WHERE o.score IS NOT NULL
    ) o ON true
    GROUP BY bf.id, bf.entity_id, bf.bucket_period
  )
  SELECT * FROM arms
  ORDER BY bucket_period, cat NULLS FIRST, sub NULLS FIRST, id
  $q$, 5
)
UNION ALL
-- Case 1c: negated jsonb_path_exists with keyed_dim (exercises NULL / non-array / empty notes rows)
SELECT * FROM pg_temp.check_case(
  '4C-1c_negated_jpe',
  $q$
  WITH scoped_entities AS NOT MATERIALIZED (
    SELECT e.* FROM entities e
    WHERE e.id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.deleted_at IS NULL AND ec.cluster_id IN (100))
  ),
  periods AS (
    SELECT * FROM (VALUES
      ('p1', daterange('2025-07-01', '2026-06-30', '[]')),
      ('p0', daterange('2024-07-01', '2025-06-30', '[]'))
    ) AS p(period, rng)
  )
  SELECT p.period,
         CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat,
         CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_sub ELSE rm.mapped_sub END AS sub,
         round(avg(o.score)::numeric, 6) AS avg_score, count(f.id) AS cnt
  FROM facts f
  INNER JOIN periods p ON f.event_date <@ p.rng
  INNER JOIN scoped_entities e ON e.id = f.entity_id
  INNER JOIN LATERAL (
    SELECT cat AS src_cat, sub AS src_sub, pol, score
    FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text, pol text, score float)
    WHERE o.score IS NOT NULL
  ) o ON true
  LEFT JOIN LATERAL (
    SELECT lm.mapped_cat, lm.mapped_sub
    FROM label_maps lm
    WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[]
      AND lm.mapped_cat IS NOT NULL
      AND lm.entity_kind = e.kind
      AND lm.cat = o.src_cat
      AND lm.sub = o.src_sub
      AND NOT jsonb_exists(f.items, 'mapped')
    LIMIT 1
  ) rm ON true
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND NOT jsonb_path_exists(f.notes, '$[*] ? (@.type == "mgr")')
    AND (CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END) IS NOT NULL
  GROUP BY 1, 2, 3
  ORDER BY 1, 2, 3
  $q$, 2
)
UNION ALL
-- Case 1d: empty cluster match set (0 rows)
SELECT * FROM pg_temp.check_case(
  '4C-1d_empty_cluster',
  $q$
  WITH scoped_entities AS NOT MATERIALIZED (
    SELECT e.* FROM entities e
    WHERE e.id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.deleted_at IS NULL AND ec.cluster_id IN (999))
  ),
  periods AS (
    SELECT * FROM (VALUES
      ('p1', daterange('2025-07-01', '2026-06-30', '[]'))
    ) AS p(period, rng)
  )
  SELECT p.period,
         CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat,
         count(f.id) AS cnt
  FROM facts f
  INNER JOIN periods p ON f.event_date <@ p.rng
  INNER JOIN scoped_entities e ON e.id = f.entity_id
  INNER JOIN LATERAL (
    SELECT cat AS src_cat, sub AS src_sub, pol, score
    FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text, pol text, score float)
    WHERE o.score IS NOT NULL
  ) o ON true
  LEFT JOIN LATERAL (
    SELECT lm.mapped_cat
    FROM label_maps lm
    WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[]
      AND lm.mapped_cat IS NOT NULL
      AND lm.entity_kind = e.kind
      AND lm.cat = o.src_cat
      AND lm.sub = o.src_sub
      AND NOT jsonb_exists(f.items, 'mapped')
    LIMIT 1
  ) rm ON true
  WHERE f.deleted_at IS NULL
    AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
    AND jsonb_path_exists(f.notes, '$[*] ? (@.type == "mgr")')
    AND (CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END) IS NOT NULL
  GROUP BY 1, 2
  ORDER BY 1, 2
  $q$, 2
);

-- Raising soundness edge cases: div-by-zero and strict jsonb_path_exists must match PG SQLSTATE
SELECT tc,
       pg_temp.err_state(q, false) AS pg_err,
       pg_temp.err_state(q, true) AS sift_err,
       pg_temp.err_state(q, false) = pg_temp.err_state(q, true) AS parity_ok
FROM (VALUES
  ('4C-1_raise_div0_filtered', $q$
    WITH scoped_entities AS NOT MATERIALIZED (
      SELECT e.* FROM entities e
      WHERE e.id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.deleted_at IS NULL AND ec.cluster_id IN (100))
    )
    SELECT CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat, count(*) AS cnt
    FROM facts f
    INNER JOIN scoped_entities e ON e.id = f.entity_id
    INNER JOIN LATERAL (
      SELECT cat AS src_cat, sub AS src_sub, score
      FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text, score float)
      WHERE o.score IS NOT NULL
    ) o ON true
    LEFT JOIN LATERAL (
      SELECT lm.mapped_cat
      FROM label_maps lm
      WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[]
        AND lm.mapped_cat IS NOT NULL
        AND lm.entity_kind = e.kind
        AND lm.cat = o.src_cat
        AND lm.sub = o.src_sub
        AND NOT jsonb_exists(f.items, 'mapped')
      LIMIT 1
    ) rm ON true
    WHERE f.deleted_at IS NULL
      AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
      AND (10 / (f.id - 20)) > 0
      AND jsonb_path_exists(f.notes, '$[*] ? (@.type == "mgr")')
    GROUP BY 1
  $q$),
  ('4C-1_raise_div0_hit', $q$
    WITH scoped_entities AS NOT MATERIALIZED (
      SELECT e.* FROM entities e
      WHERE e.id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.deleted_at IS NULL AND ec.cluster_id IN (100))
    )
    SELECT CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat, count(*) AS cnt
    FROM facts f
    INNER JOIN scoped_entities e ON e.id = f.entity_id
    INNER JOIN LATERAL (
      SELECT cat AS src_cat, sub AS src_sub, score
      FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text, score float)
      WHERE o.score IS NOT NULL
    ) o ON true
    LEFT JOIN LATERAL (
      SELECT lm.mapped_cat
      FROM label_maps lm
      WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[]
        AND lm.mapped_cat IS NOT NULL
        AND lm.entity_kind = e.kind
        AND lm.cat = o.src_cat
        AND lm.sub = o.src_sub
        AND NOT jsonb_exists(f.items, 'mapped')
      LIMIT 1
    ) rm ON true
    WHERE f.deleted_at IS NULL
      AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
      AND (10 / (f.id - 24)) > 0
      AND jsonb_path_exists(f.notes, '$[*] ? (@.type == "mgr")')
    GROUP BY 1
  $q$),
  ('4C-1_raise_strict_jpe', $q$
    WITH scoped_entities AS NOT MATERIALIZED (
      SELECT e.* FROM entities e
      WHERE e.id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.deleted_at IS NULL AND ec.cluster_id IN (100))
    )
    SELECT CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat, count(*) AS cnt
    FROM facts f
    INNER JOIN scoped_entities e ON e.id = f.entity_id
    INNER JOIN LATERAL (
      SELECT cat AS src_cat, sub AS src_sub, score
      FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text, score float)
      WHERE o.score IS NOT NULL
    ) o ON true
    LEFT JOIN LATERAL (
      SELECT lm.mapped_cat
      FROM label_maps lm
      WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[]
        AND lm.mapped_cat IS NOT NULL
        AND lm.entity_kind = e.kind
        AND lm.cat = o.src_cat
        AND lm.sub = o.src_sub
        AND NOT jsonb_exists(f.items, 'mapped')
      LIMIT 1
    ) rm ON true
    WHERE f.deleted_at IS NULL
      AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
      AND jsonb_path_exists(f.notes, 'strict $[*] ? (@.type == "mgr")', '{}'::jsonb, false)
    GROUP BY 1
  $q$)
) AS v(tc, q);

-- Scan counts of the lookup index include the hidden arms of Sift Two-Level Aggregate.
CREATE FUNCTION pg_temp.mapped_rows(predicate text, map_filter text, max_rows int)
RETURNS text LANGUAGE sql AS $$
SELECT format($q$
  SELECT bf.id, bf.entity_id, bf.bucket_period,
         CASE WHEN jsonb_exists(bf.items, 'mapped') THEN o.cat ELSE rm.mapped_cat END AS cat,
         CASE WHEN jsonb_exists(bf.items, 'mapped') THEN o.sub ELSE rm.mapped_sub END AS sub,
         o.score
  FROM base_facts bf
  CROSS JOIN LATERAL (
    SELECT cat, sub, score
    FROM jsonb_to_recordset(bf.items['entries']) AS o(cat text, sub text, pol text, score float8)
    WHERE score IS NOT NULL
  ) o
  LEFT JOIN LATERAL (
    SELECT lm.mapped_cat, lm.mapped_sub
    FROM label_maps lm
    WHERE coalesce(lm.scope_ids, '{}'::int[]) = '{}'::int[]
      AND lm.entity_kind = bf.entity_kind AND lm.cat = o.cat AND lm.sub = o.sub
      AND NOT jsonb_exists(bf.items, 'mapped') AND %2$s
    LIMIT %3$s
  ) rm ON true
  WHERE (CASE WHEN jsonb_exists(bf.items, 'mapped') THEN o.cat ELSE rm.mapped_cat END) IS NOT NULL
    AND %1$s
$q$, predicate, map_filter, max_rows);
$$;

CREATE FUNCTION pg_temp.aggregate_arm(arm_source text, with_sub bool)
RETURNS text LANGUAGE sql AS $$
SELECT format('SELECT id, entity_id, bucket_period, cat, %s AS sub, avg(score) AS score, count(id) AS cnt
               FROM %I GROUP BY %s',
              CASE WHEN with_sub THEN 'sub' ELSE 'NULL::text' END, arm_source,
              CASE WHEN with_sub THEN '1,2,3,4,5' ELSE '1,2,3,4' END);
$$;

CREATE FUNCTION pg_temp.query_of(variant text, entity_filter text DEFAULT 'true')
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  first_arm text := pg_temp.aggregate_arm('mapped_rows', true);
  second_arm text := pg_temp.aggregate_arm('mapped_rows', false);
  other_rows text;
BEGIN
  IF variant IN ('predicate', 'lookup filter', 'limit') THEN
    other_rows := pg_temp.mapped_rows(
      CASE WHEN variant = 'predicate' THEN 'o.score >= 7' ELSE 'true' END,
      CASE WHEN variant = 'lookup filter' THEN 'lm.mapped_cat = ''cat_a''' ELSE 'lm.mapped_cat IS NOT NULL' END,
      CASE WHEN variant = 'limit' THEN 2 ELSE 1 END);
    second_arm := pg_temp.aggregate_arm('other_rows', false);
  END IF;
  RETURN format($q$
WITH scoped_entities AS MATERIALIZED (
  SELECT e.* FROM entities e
  WHERE e.id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.deleted_at IS NULL AND ec.cluster_id IN (100))
),
periods AS MATERIALIZED (
  SELECT * FROM (VALUES ('p1', daterange('2025-07-01', '2026-06-30', '[]')),
                        ('p0', daterange('2024-07-01', '2025-06-30', '[]'))) AS p(period, rng)
),
base_facts AS (
  SELECT f.*, p.period AS bucket_period, e.kind AS entity_kind
  FROM facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN scoped_entities e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND jsonb_path_exists(f.notes, '$[*] ? (@.type == "mgr")')
    AND %1$s
),
mapped_rows AS %6$s (%2$s),
%3$s
arms AS (
  %4$s
  UNION ALL
  %5$s
  UNION ALL
  SELECT bf.id, bf.entity_id, bf.bucket_period, NULL::text, NULL::text, avg(o.score), count(bf.id)
  FROM base_facts bf
  CROSS JOIN LATERAL (
    SELECT score FROM jsonb_to_recordset(bf.items['entries']) AS o(cat text, sub text, pol text, score float8)
    WHERE score IS NOT NULL
  ) o
  GROUP BY 1,2,3
)
SELECT cat, sub, bucket_period, sum(cnt), round(avg(score)::numeric, 6) AS avg_score, count(DISTINCT id)
FROM arms
GROUP BY 1,2,3
$q$, entity_filter, pg_temp.mapped_rows('true', 'lm.mapped_cat IS NOT NULL', 1),
     CASE WHEN other_rows IS NOT NULL THEN format('other_rows AS NOT MATERIALIZED (%s),', other_rows) END,
     CASE WHEN variant = 'subset first' THEN second_arm ELSE first_arm END,
     CASE WHEN variant = 'subset first' THEN first_arm ELSE second_arm END,
     CASE WHEN other_rows IS NULL THEN 'MATERIALIZED' ELSE 'NOT MATERIALIZED' END);
END;
$$;

CREATE FUNCTION pg_temp.verify(variant text, q text, lookup_index regclass DEFAULT 'label_maps_uniq')
RETURNS TABLE (test text, arms int, searches bigint, parity bool)
LANGUAGE plpgsql AS $$
DECLARE
  plan_line text;
  before_searches bigint := pg_stat_get_xact_numscans(lookup_index);
BEGIN
  test := variant;
  PERFORM set_config('sift.enable_agg', 'on', true);
  FOR plan_line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
    IF plan_line ~ 'Input Aggregate Count: ' THEN
      arms := substring(plan_line from 'Input Aggregate Count: (\d+)')::int;
    END IF;
  END LOOP;
  searches := pg_stat_get_xact_numscans(lookup_index) - before_searches;
  EXECUTE 'CREATE TEMP TABLE sift_result ON COMMIT DROP AS ' || q;
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE 'CREATE TEMP TABLE pg_result ON COMMIT DROP AS ' || q;
  SELECT NOT EXISTS (
    (TABLE sift_result EXCEPT ALL TABLE pg_result)
    UNION ALL
    (TABLE pg_result EXCEPT ALL TABLE sift_result)
  ) INTO parity;
  DROP TABLE sift_result, pg_result;
  RETURN NEXT;
END;
$$;

\pset format unaligned
SELECT checks.* FROM (VALUES ('superset first'), ('subset first'), ('predicate'), ('lookup filter'), ('limit')) t(variant)
CROSS JOIN LATERAL pg_temp.verify(variant, pg_temp.query_of(variant)) checks;

SELECT * FROM pg_temp.verify('lateral rescan',
  'SELECT v.id, q.* FROM (VALUES (1), (8)) AS v(id) CROSS JOIN LATERAL (' ||
  pg_temp.query_of('superset first', 'f.entity_id <= v.id') || ') q');

CREATE FUNCTION pg_temp.check_prepared()
RETURNS TABLE (first_parity bool, second_parity bool, values_differ bool)
LANGUAGE plpgsql AS $$
DECLARE
  q text := 'SELECT jsonb_agg(t ORDER BY cat, sub, bucket_period) FROM (' ||
            pg_temp.query_of('superset first', 'f.entity_id <= $1') || ') t';
  first_pg jsonb;
  second_pg jsonb;
  first_sift jsonb;
  second_sift jsonb;
BEGIN
  SET LOCAL plan_cache_mode = force_generic_plan;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'PREPARE pg_arm(int) AS ' || q;
  EXECUTE 'EXECUTE pg_arm(4)' INTO first_pg;
  EXECUTE 'EXECUTE pg_arm(8)' INTO second_pg;

  SET LOCAL sift.enable_agg = on;
  EXECUTE 'PREPARE sift_arm(int) AS ' || q;
  EXECUTE 'EXECUTE sift_arm(4)' INTO first_sift;
  EXECUTE 'EXECUTE sift_arm(8)' INTO second_sift;
  DEALLOCATE pg_arm;
  DEALLOCATE sift_arm;
  RETURN QUERY SELECT first_sift IS NOT DISTINCT FROM first_pg,
                      second_sift IS NOT DISTINCT FROM second_pg,
                      first_pg IS DISTINCT FROM second_pg;
END;
$$;

SELECT * FROM pg_temp.check_prepared();

-- OFFSET 0 keeps the nested loop as one dimension and Group Order puts the sort inside its key producer.
CREATE FUNCTION pg_temp.ordered_arm(ordering text, key_filter text DEFAULT 'true',
                                    map_filter text DEFAULT 'true', fact_source regclass DEFAULT 'facts')
RETURNS text LANGUAGE sql AS $$
SELECT format($q$
  SELECT d.kind, count(*) AS n
  FROM %s f JOIN (
    SELECT kg.entity_id, lm.kind
    FROM (SELECT entity_id FROM facts WHERE %s GROUP BY entity_id ORDER BY entity_id %s) kg
    CROSS JOIN LATERAL (SELECT kind FROM entities lm WHERE lm.id = kg.entity_id AND %s LIMIT 1) lm
    OFFSET 0
  ) d ON d.entity_id = f.entity_id
  GROUP BY d.kind
$q$, fact_source, key_filter, ordering, map_filter);
$$;

SET LOCAL sift.agg_force = on;
SET LOCAL enable_seqscan = off;
SELECT checks.* FROM (VALUES ('same order', 'ASC NULLS LAST'), ('reverse order', 'DESC NULLS LAST'),
                             ('different NULL order', 'ASC NULLS FIRST')) t(variant, ordering)
CROSS JOIN LATERAL pg_temp.verify(variant,
  pg_temp.ordered_arm('ASC NULLS LAST') || ' UNION ALL ' || pg_temp.ordered_arm(ordering), 'entities_pkey') checks;
-- Separate fact indexes keep scan fusion from executing the second lookup before the setter.
CREATE TEMP TABLE other_facts AS SELECT entity_id FROM facts;
CREATE INDEX other_facts_sift ON other_facts USING sift_col (entity_id);
ANALYZE other_facts;
SELECT checks.* FROM (VALUES
  ('stable lookup', 'kind_a', 'kind_b', 'true', 'lm.kind = current_setting(''application_name'')'),
  ('stable key producer', '2', '3', 'entity_id % current_setting(''application_name'')::int = 1', 'true'),
  ('current user lookup', 'kind_a', 'kind_b', 'true', 'lm.kind <> CURRENT_USER::text')
) t(variant, value_a, value_b, key_filter, map_filter)
CROSS JOIN LATERAL pg_temp.verify(variant,
  format('SELECT set_config(''application_name'', %L, true) AS kind, 0::bigint AS n UNION ALL ', value_a) ||
  pg_temp.ordered_arm('ASC NULLS LAST', key_filter, map_filter) ||
  format(' UNION ALL SELECT set_config(''application_name'', %L, true), 0::bigint UNION ALL ', value_b) ||
  pg_temp.ordered_arm('ASC NULLS LAST', key_filter, map_filter, 'other_facts'), 'entities_pkey') checks;

CREATE FUNCTION pg_temp.lookup_arm(sub text, predicate text) RETURNS text LANGUAGE sql AS $$
SELECT format($q$
  SELECT d.kind, f.id, %s AS sub, count(f.id) AS n
  FROM facts f JOIN (
    SELECT k.entity_id, lm.kind
    FROM (SELECT DISTINCT entity_id FROM facts) k
    CROSS JOIN LATERAL (SELECT kind FROM entities lm WHERE lm.id = k.entity_id LIMIT 1) lm
    OFFSET 0
  ) d ON d.entity_id = f.entity_id
  WHERE %s
  GROUP BY 1, 2, 3
$q$, sub, predicate);
$$;

-- The first outer arm has a distinct scan qual, but its lookup key producer matches the second arm.
CREATE FUNCTION pg_temp.check_lookup_fusion(workers int)
RETURNS TABLE (test text, arms int, searches bigint, parity bool) LANGUAGE plpgsql AS $$
DECLARE
  q text := pg_temp.lookup_arm('f.entity_id', 'jsonb_path_exists(f.notes, ''$[*] ? (@.type == "mgr")'')') ||
            ' UNION ALL ' || pg_temp.lookup_arm('NULL::int', 'true');
BEGIN
  PERFORM set_config('max_parallel_workers_per_gather', workers::text, true);
  RETURN QUERY SELECT * FROM pg_temp.verify('append', q, 'entities_pkey');
  RETURN QUERY SELECT v.*
  FROM (VALUES ('base', 'kind'), ('jsonb dimension', 'jsonb_build_object(''kind'', kind)')) d(label, expr)
  CROSS JOIN LATERAL pg_temp.verify(d.label, format($q$
    WITH periods(period) AS (VALUES (1), (2))
    SELECT %s AS dim, sub, p.period, sum(n), count(DISTINCT id)
    FROM (%s) a JOIN periods p ON p.period = (a.id %% 2) + 1
    GROUP BY 1, 2, 3
  $q$, d.expr, q), 'entities_pkey') v;
END;
$$;

SELECT 0 AS workers, checks.* FROM pg_temp.check_lookup_fusion(0) checks;
SELECT 2 AS workers, checks.* FROM pg_temp.check_lookup_fusion(2) checks;

ALTER TABLE entities ADD COLUMN b bytea, ADD COLUMN x float8;
UPDATE entities SET b = decode(CASE WHEN id % 2 = 0 THEN '61' ELSE '5c783631' END, 'hex'),
                    x = CASE WHEN id % 2 = 0 THEN 1.23456789012345 ELSE 1.23456789 END;
ANALYZE entities;
CREATE TEMP TABLE session_keys AS
SELECT id AS entity_id, kind, b, x, CASE WHEN id % 2 = 0 THEN 'sift_role_a' ELSE 'sift_role_b' END AS role_name,
       timestamptz '2025-06-16 00:00+00' + (id % 2) * interval '4 hours' AS ts
FROM entities;
CREATE INDEX session_keys_sift ON session_keys USING sift_col (entity_id, kind, b, x, role_name, ts);
ANALYZE session_keys;

CREATE TEMP TABLE heap_facts AS SELECT entity_id FROM facts;
CREATE TEMP TABLE heap_other_facts AS SELECT entity_id FROM other_facts;

CREATE ROLE sift_role_a;
CREATE ROLE sift_role_b;
GRANT SELECT ON heap_facts, heap_other_facts, entities, session_keys TO sift_role_a, sift_role_b;

CREATE FUNCTION pg_temp.session_arm(shape text, predicate text, fact_source regclass)
RETURNS text LANGUAGE sql AS $$
SELECT CASE shape
  WHEN 'lateral leaf' THEN pg_temp.ordered_arm('ASC NULLS LAST', 'true', predicate, fact_source)
  WHEN 'key producer' THEN format($q$
    SELECT d.kind, count(*) AS n FROM %s f JOIN (
      SELECT kg.entity_id, lm.kind
      FROM (SELECT DISTINCT entity_id FROM session_keys WHERE %s) kg
      CROSS JOIN LATERAL (SELECT kind FROM entities lm WHERE lm.id = kg.entity_id LIMIT 1) lm
      OFFSET 0
    ) d ON d.entity_id = f.entity_id GROUP BY d.kind
  $q$, fact_source, predicate)
  ELSE format('SELECT lm.kind, count(*) AS n FROM %s f JOIN entities lm ON lm.id = f.entity_id
               WHERE %s GROUP BY lm.kind', fact_source, predicate)
END
$$;

CREATE FUNCTION pg_temp.session_query(guc text, first_value text, second_value text, first_arm text, second_arm text)
RETURNS text LANGUAGE sql AS $$
SELECT format('SELECT set_config(%1$L, %2$L, true) AS kind, 0::bigint AS n UNION ALL %3$s
               UNION ALL SELECT set_config(%1$L, %4$L, true), 0::bigint UNION ALL %5$s',
              guc, first_value, first_arm, second_value, second_arm)
$$;

SELECT checks.* FROM (VALUES ('lateral leaf'), ('key producer'), ('plain dimension')) s(shape)
CROSS JOIN (VALUES
  ('bytea_output', 'escape', 'hex', $$b::text = 'a'$$),
  ('extra_float_digits', '1', '-5', $$x::text = '1.23456789012345'$$)
) g(guc, first_value, second_value, predicate)
CROSS JOIN LATERAL pg_temp.verify(s.shape || ' ' || g.guc,
  pg_temp.session_query(g.guc, g.first_value, g.second_value,
    pg_temp.session_arm(s.shape, g.predicate, 'facts'),
    pg_temp.session_arm(s.shape, g.predicate, 'other_facts')), 'entities_pkey') checks;

SELECT checks.* FROM (VALUES
  ('application_name', 'kind_a', 'kind_b', $$kind = current_setting('application_name')$$),
  ('role', 'sift_role_a', 'sift_role_b', $$role_name = CURRENT_ROLE::text$$),
  ('TimeZone', 'UTC', 'America/New_York', $$ts::date = date '2025-06-16'$$),
  ('TimeZone', 'UTC', 'America/New_York', $$ts = ANY(ARRAY[date '2025-06-16'])$$),
  ('bytea_output', 'escape', 'hex', $$b::text = 'a'$$),
  ('extra_float_digits', '1', '-5', $$x::text = '1.23456789012345'$$)
) g(guc, first_value, second_value, predicate)
CROSS JOIN LATERAL pg_temp.verify('key scan ' || g.guc,
  pg_temp.session_query(g.guc, g.first_value, g.second_value,
    pg_temp.session_arm('key producer', g.predicate, 'heap_facts'),
    pg_temp.session_arm('key producer', g.predicate, 'heap_other_facts')), 'entities_pkey') checks;
RESET ROLE;

CREATE EXTENSION pg_sift_helpers;

-- Matching fact scans can fuse, and different fact scans can still share their dimension.
SELECT g.guc, scope, sift_helpers.agg_arms_in_one_pass(q) AS shared, sift_helpers.agg_fuse_agrees(q) AS parity
FROM (VALUES
  ('bytea_output', 'escape', 'hex', $$textin(byteaout(lm.b)) = 'a'$$),
  ('extra_float_digits', '1', '-5', $$textin(float8out(lm.x)) = '1.23456789012345'$$)
) g(guc, first_value, second_value, predicate)
CROSS JOIN (VALUES ('scan fusion', 'facts'::regclass), ('shared dimension', 'other_facts'::regclass)) s(scope, second_fact)
CROSS JOIN LATERAL (SELECT pg_temp.session_query(guc, first_value, second_value,
  pg_temp.session_arm('plain dimension', predicate, 'facts'),
  pg_temp.session_arm('plain dimension', predicate, second_fact)) AS q) query
ORDER BY scope, g.guc;
\pset format aligned

ROLLBACK;
