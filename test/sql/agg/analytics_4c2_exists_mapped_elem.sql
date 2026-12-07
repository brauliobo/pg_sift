-- Analytics Track 4C / Worker 2: EXISTS(SubPlan) with LEFT JOIN LATERAL keyed_dim +
-- semi-chained main dim + post-unnest x->resid in star_filter_covers_cut().
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.agg_force = off;
SET sift.test_create_format1 = off;

BEGIN;

SET LOCAL work_mem = '512kB';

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
  tag text NOT NULL,
  doc jsonb NOT NULL,
  notes jsonb NOT NULL,
  items jsonb,
  CONSTRAINT facts_entries_arr_chk CHECK (jsonb_typeof(items->'entries') = 'array')
);
INSERT INTO facts (id, entity_id, event_date, deleted_at, tag, doc, notes, items)
SELECT
  g,
  1 + (g % 20),
  CASE WHEN g % 2 = 0
       THEN DATE '2025-07-01' + (g % 300)
       ELSE DATE '2024-07-01' + (g % 300) END,
  CASE WHEN g % 50 = 0 THEN TIMESTAMP '2025-08-01 00:00:00' ELSE NULL END,
  CASE WHEN g = 1 THEN 'bad_num' ELSE ((g % 10) + 1)::text END,
  jsonb_build_object(
    'm1', (5.0 + (g % 5))::float8,
    'm2', (4.0 + (g % 6))::float8
  ),
  CASE WHEN g % 3 = 0
       THEN jsonb_build_array(jsonb_build_object('type', 'mgr', 'body', 'ok'))
       ELSE '[]'::jsonb END,
  CASE WHEN g % 41 = 0 THEN NULL
       WHEN g % 37 = 0 THEN '{"entries":[]}'::jsonb
       WHEN g % 4 = 0 THEN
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

CREATE INDEX facts_btree ON facts (entity_id, event_date, deleted_at);
CREATE INDEX facts_sift_col ON facts
  USING sift_col (id, entity_id, event_date, deleted_at, tag, doc, notes, items)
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
                       AND n->>'Custom Plan Provider' IN ('Sift Aggregate', 'Sift Two-Level Aggregate'))::int,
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

-- Case 0 (control): keyed_dim without EXISTS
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
-- Case 2a: single-arm jsonb_each_text(doc) + EXISTS(LEFT JOIN LATERAL label_maps LIMIT 1)
SELECT * FROM pg_temp.check_case(
  '4C-2a_each_exists_dim',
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
  SELECT p.period, d.key AS metric, count(*) AS cnt, round(avg(d.value::float8)::numeric, 6) AS avg_val
  FROM facts f
  INNER JOIN periods p ON f.event_date <@ p.rng
  INNER JOIN scoped_entities e ON e.id = f.entity_id
  CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND EXISTS (
      SELECT 1
      FROM LATERAL (
        SELECT cat AS src_cat, sub AS src_sub, pol, score
        FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text, pol text, score float)
        WHERE o.score IS NOT NULL
      ) o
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
      WHERE (CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END) = 'cat_a'
        AND o.pol = 'pos'
    )
  GROUP BY p.period, d.key
  ORDER BY p.period, d.key
  $q$, 2
)
UNION ALL
-- Case 2b: full 3-arm CTE + EXISTS(LEFT JOIN LATERAL label_maps LIMIT 1) with cat = 'cat_a'
SELECT * FROM pg_temp.check_case(
  '4C-2b_3arm_exists_cat',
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
      AND EXISTS (
        SELECT 1
        FROM LATERAL (
          SELECT cat AS src_cat, sub AS src_sub, pol, score
          FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text, pol text, score float)
          WHERE o.score IS NOT NULL
        ) o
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
        WHERE (CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END) = 'cat_a'
      )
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
    SELECT id, entity_id, bucket_period, cat, sub, max(score) AS score, count(id) AS cnt
    FROM mapped_rows GROUP BY id, entity_id, bucket_period, cat, sub
    UNION ALL
    SELECT id, entity_id, bucket_period, cat, NULL::text AS sub, max(score) AS score, count(id) AS cnt
    FROM mapped_rows GROUP BY id, entity_id, bucket_period, cat
    UNION ALL
    SELECT bf.id, bf.entity_id, bf.bucket_period, NULL::text AS cat, NULL::text AS sub, max(o.score) AS score, count(bf.id) AS cnt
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
-- Case 2c: full 3-arm CTE + EXISTS with cat = 'cat_a' AND pol = 'pos'
SELECT * FROM pg_temp.check_case(
  '4C-2c_3arm_exists_cat_pol',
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
      AND EXISTS (
        SELECT 1
        FROM LATERAL (
          SELECT cat AS src_cat, sub AS src_sub, pol, score
          FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text, pol text, score float)
          WHERE o.score IS NOT NULL
        ) o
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
        WHERE (CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END) = 'cat_a'
          AND o.pol = 'pos'
      )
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
    SELECT id, entity_id, bucket_period, cat, sub, max(score) AS score, count(id) AS cnt
    FROM mapped_rows GROUP BY id, entity_id, bucket_period, cat, sub
    UNION ALL
    SELECT id, entity_id, bucket_period, cat, NULL::text AS sub, max(score) AS score, count(id) AS cnt
    FROM mapped_rows GROUP BY id, entity_id, bucket_period, cat
    UNION ALL
    SELECT bf.id, bf.entity_id, bf.bucket_period, NULL::text AS cat, NULL::text AS sub, max(o.score) AS score, count(bf.id) AS cnt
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
);

-- Soundness: LEFT JOIN ... ON ... AND EXISTS(LEFT JOIN LATERAL label_maps LIMIT 1) preserves unmatched outer rows,
-- and NULL / empty / unmapped items match PG identically.
SELECT name, parity_ok FROM pg_temp.check_case(
  '4C-2_left_on_exists_dim',
  $q$
  SELECT d.key AS metric, count(*) AS cnt, count(e.id) AS matched
  FROM facts f
  CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
  LEFT JOIN entities e ON e.id = f.entity_id AND e.id <= 8 AND EXISTS (
    SELECT 1
    FROM LATERAL (
      SELECT cat AS src_cat, sub AS src_sub, score
      FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text, score float)
      WHERE o.score IS NOT NULL
    ) o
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
    WHERE (CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END) = 'cat_a'
  )
  WHERE f.deleted_at IS NULL
  GROUP BY d.key
  ORDER BY d.key
  $q$, 0
)
UNION ALL
SELECT name, parity_ok FROM pg_temp.check_case(
  '4C-2_null_empty_unmapped',
  $q$
  SELECT f.id, count(*) AS cnt
  FROM facts f
  INNER JOIN entities e ON e.id = f.entity_id
  CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
  WHERE f.deleted_at IS NULL
    AND (f.items IS NULL OR jsonb_array_length(f.items->'entries') = 0 OR f.id % 5 <> 0)
    AND EXISTS (
      SELECT 1
      FROM LATERAL (
        SELECT cat AS src_cat, sub AS src_sub, score
        FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text, score float)
        WHERE o.score IS NOT NULL
      ) o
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
      WHERE (CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END) = 'cat_a'
    )
  GROUP BY f.id
  ORDER BY f.id
  $q$, 0
);

-- Soundness: 22P02 raising parity beside EXISTS(keyed_dim) and 3-arm CTE with post-unnest resid
SELECT tc,
       pg_temp.err_state(q, false) AS pg_err,
       pg_temp.err_state(q, true) AS sift_err,
       pg_temp.err_state(q, false) = pg_temp.err_state(q, true) AS parity_ok
FROM (VALUES
  ('4C-2_raise_each_exists_dim', $q$
    WITH scoped_entities AS NOT MATERIALIZED (
      SELECT e.* FROM entities e
      WHERE e.id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.deleted_at IS NULL AND ec.cluster_id IN (100))
    )
    SELECT d.key, count(*)
    FROM facts f
    INNER JOIN scoped_entities e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
    WHERE f.deleted_at IS NULL
      AND f.tag::int4 > 0
      AND EXISTS (
        SELECT 1
        FROM LATERAL (
          SELECT cat AS src_cat, sub AS src_sub, pol, score
          FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text, pol text, score float)
          WHERE o.score IS NOT NULL
        ) o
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
        WHERE (CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END) = 'cat_a'
      )
    GROUP BY d.key
  $q$),
  ('4C-2_raise_cte_exists_dim', $q$
    WITH scoped_entities AS NOT MATERIALIZED (
      SELECT e.* FROM entities e
      WHERE e.id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.deleted_at IS NULL AND ec.cluster_id IN (100))
    ),
    base_facts AS (
      SELECT f.*, e.kind AS entity_kind
      FROM facts f
      INNER JOIN scoped_entities e ON e.id = f.entity_id
      WHERE f.deleted_at IS NULL
        AND f.tag::int4 > 0
        AND EXISTS (
          SELECT 1
          FROM LATERAL (
            SELECT cat AS src_cat, sub AS src_sub, score
            FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text, score float)
            WHERE o.score IS NOT NULL
          ) o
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
          WHERE (CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END) = 'cat_a'
        )
    ),
    mapped_rows AS MATERIALIZED (
      SELECT bf.id, mo.cat, mo.score
      FROM base_facts bf
      INNER JOIN LATERAL (
        SELECT
          CASE WHEN jsonb_exists(bf.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat,
          o.score
        FROM LATERAL (
          SELECT cat AS src_cat, sub AS src_sub, score
          FROM jsonb_to_recordset(bf.items['entries']) AS o(cat text, sub text, score float)
          WHERE o.score IS NOT NULL
        ) o
        LEFT JOIN LATERAL (
          SELECT lm.mapped_cat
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
    )
    SELECT id, cat, count(*) FROM mapped_rows GROUP BY id, cat
    UNION ALL
    SELECT bf.id, NULL::text, count(*) FROM base_facts bf
    INNER JOIN LATERAL (
      SELECT score FROM jsonb_to_recordset(bf.items['entries']) AS o(cat text, sub text, score float)
      WHERE o.score IS NOT NULL
    ) o ON true
    GROUP BY bf.id
  $q$)
) AS v(tc, q);

-- Un-CHECKed table with covered outer filters still uses keyed_dim + Sift Aggregate
CREATE TEMP TABLE facts_nocheck (LIKE facts EXCLUDING CONSTRAINTS);
INSERT INTO facts_nocheck SELECT * FROM facts;
CREATE INDEX facts_nocheck_btree ON facts_nocheck (entity_id, event_date, deleted_at);
CREATE INDEX facts_nocheck_col ON facts_nocheck
  USING sift_col (id, entity_id, event_date, deleted_at, tag, doc, notes, items)
  WITH (
    key_order = 'entity_id, event_date',
    paths = 'doc.* float8, notes[]{type text}, items.mapped astext, items.entries[]{cat astext, sub astext, pol astext, score float8}',
    buckets = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]'
  );
ANALYZE facts_nocheck;

SELECT * FROM pg_temp.check_case(
  '4C-2_nocheck_plain_exists',
  $q$
  SELECT count(*) AS cnt
  FROM facts_nocheck f
  INNER JOIN entities e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
    AND EXISTS (
      SELECT 1
      FROM LATERAL (
        SELECT cat AS src_cat, sub AS src_sub, pol, score
        FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text, pol text, score float)
        WHERE o.score IS NOT NULL
      ) o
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
      WHERE (CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END) = 'cat_a'
    )
  $q$, 2
)
UNION ALL
SELECT * FROM pg_temp.check_case(
  '4C-2_nocheck_keyed_dim',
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
  SELECT p.period, d.key AS metric, count(*) AS cnt
  FROM facts_nocheck f
  INNER JOIN periods p ON f.event_date <@ p.rng
  INNER JOIN scoped_entities e ON e.id = f.entity_id
  CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
  WHERE f.deleted_at IS NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
      OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
    AND EXISTS (
      SELECT 1
      FROM LATERAL (
        SELECT cat AS src_cat, sub AS src_sub, pol, score
        FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text, pol text, score float)
        WHERE o.score IS NOT NULL
      ) o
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
      WHERE (CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END) = 'cat_a'
        AND o.pol = 'pos'
    )
  GROUP BY p.period, d.key
  ORDER BY p.period, d.key
  $q$, 2
);

-- Adversarial soundness: dirty row (items = '{"entries":"not_an_array"}') dropped by an un-included
-- range subquery dim or another EXISTS filter must NOT spuriously raise 22023 when PG succeeds.
CREATE TEMP TABLE periods_sub (period text NOT NULL, rng daterange NOT NULL);
INSERT INTO periods_sub VALUES ('p1', daterange('2025-07-01', '2026-06-30', '[]'));
CREATE TEMP TABLE facts_adv (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb NOT NULL, items jsonb);
INSERT INTO facts_adv
SELECT g, 1 + (g % 20), DATE '2025-08-01', '{"m1":5.0}'::jsonb, '{"entries":[{"cat":"raw_a","sub":"raw_s1"}]}'::jsonb
FROM generate_series(1, 2000) g;
INSERT INTO facts_adv VALUES
  (9998, 1, DATE '2025-08-01', '{"m1":5.0}'::jsonb, '{"entries":"not_an_array"}'::jsonb),
  (9999, 1, DATE '2020-01-01', '{"m1":5.0}'::jsonb, '{"entries":"not_an_array"}'::jsonb);
CREATE INDEX facts_adv_btree ON facts_adv (entity_id, event_date);
CREATE INDEX facts_adv_col ON facts_adv USING sift_col (id, entity_id, event_date, doc, items)
  WITH (paths = 'doc.* float8, items.entries[]{cat astext, sub astext}');
ANALYZE periods_sub, facts_adv;

SELECT tc,
       pg_temp.err_state(q, false) AS pg_err,
       pg_temp.err_state(q, true) AS sift_err,
       (SELECT parity_ok FROM pg_temp.check_case(tc, q, 0)) AS parity_ok
FROM (VALUES
  ('4C-2_adv_subq_range', $q$
    SELECT p.period, d.key, count(*) AS cnt
    FROM facts_adv f
    JOIN (SELECT period, rng FROM periods_sub WHERE period = 'p1' OFFSET 0) p ON f.event_date <@ p.rng
    JOIN entities e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
    WHERE f.id <> 9998
      AND EXISTS (
      SELECT 1 FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text)
      LEFT JOIN LATERAL (
        SELECT lm.mapped_cat FROM label_maps lm
        WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[]
          AND lm.entity_kind = e.kind AND lm.cat = o.cat AND lm.sub = o.sub
        LIMIT 1
      ) rm ON true
      WHERE rm.mapped_cat = 'cat_a'
    )
    GROUP BY p.period, d.key ORDER BY p.period, d.key
  $q$),
  ('4C-2_adv_other_exists', $q$
    SELECT d.key, count(*) AS cnt
    FROM facts_adv f
    JOIN entities e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
    WHERE EXISTS (SELECT 1 FROM periods_sub ps WHERE f.id < 9000 AND ps.period = 'p1')
      AND EXISTS (
        SELECT 1 FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text)
        LEFT JOIN LATERAL (
          SELECT lm.mapped_cat FROM label_maps lm
          WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[]
            AND lm.entity_kind = e.kind AND lm.cat = o.cat AND lm.sub = o.sub
          LIMIT 1
        ) rm ON true
        WHERE rm.mapped_cat = 'cat_a'
      )
    GROUP BY d.key ORDER BY d.key
  $q$)
) AS v(tc, q);

-- Bug #2 regression: ORDER BY ... LIMIT 2 lateral dim inside EXISTS beside outer unnest
-- where row 1 fails residual and row 2 passes must return exact 200 == 200 PG parity.
CREATE TEMP TABLE lm_rank (k text NOT NULL, ord int NOT NULL, mapped_cat text NOT NULL);
INSERT INTO lm_rank VALUES ('raw_a', 1, 'wrong_cat'), ('raw_a', 2, 'cat_a');
CREATE TEMP TABLE f_rank (id int PRIMARY KEY, doc jsonb NOT NULL, items jsonb NOT NULL);
INSERT INTO f_rank
SELECT g, '{"m1":5.0,"m2":6.0}'::jsonb, '{"entries":[{"cat":"raw_a"}]}'::jsonb
FROM generate_series(1, 200) g;
CREATE INDEX f_rank_col ON f_rank USING sift_col (id, doc, items)
  WITH (paths = 'doc.* float8, items.entries[]{cat astext}');
ANALYZE lm_rank, f_rank;

  SELECT name, parity_ok FROM pg_temp.check_case(
  '4C-2_ranked_limit2_parity',
  $q$
  SELECT d.key, count(*) AS cnt
  FROM f_rank f
  CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
  WHERE EXISTS (
    SELECT 1
    FROM LATERAL jsonb_to_recordset(f.items['entries']) AS o(cat text)
    LEFT JOIN LATERAL (
      SELECT r.mapped_cat FROM lm_rank r WHERE r.k = o.cat ORDER BY r.ord LIMIT 2
    ) rm ON true
    WHERE rm.mapped_cat = 'cat_a'
  )
  GROUP BY d.key ORDER BY d.key
  $q$, 0
);

-- Part B #4: EC-contradictory quals inside EXISTS (o.v = 1 AND o.v = 2) with a shared CTE SRF must not spuriously raise 22P02
CREATE TEMP TABLE ev_4c2_ec (id int PRIMARY KEY, a int NOT NULL, items jsonb NOT NULL);
INSERT INTO ev_4c2_ec SELECT g, 1 + (g % 4), jsonb_build_array(jsonb_build_object('k', 'k0', 'v', g::text)) FROM generate_series(1, 200) g;
INSERT INTO ev_4c2_ec VALUES (99999, 2, jsonb_build_array(jsonb_build_object('k', 'k0', 'v', 'bad')));
CREATE TEMP TABLE lm_4c2_ec (k text NOT NULL, m text NOT NULL);
INSERT INTO lm_4c2_ec VALUES ('k0', 'k0');
ANALYZE ev_4c2_ec, lm_4c2_ec;

SELECT name, parity_ok FROM pg_temp.check_case(
  '4C-2_exists_ec_contradictory_no_spurious_22p02',
  $q$
  WITH base_facts AS (
    SELECT e.id, e.a, e.items
    FROM ev_4c2_ec e
    WHERE EXISTS (
      SELECT 1
      FROM LATERAL (
        SELECT it.k, it.v
        FROM jsonb_to_recordset(e.items) AS it(k text, v int)
        WHERE it.v IS NOT NULL
      ) o
      LEFT JOIN LATERAL (
        SELECT lm.m FROM lm_4c2_ec lm WHERE lm.k = o.k LIMIT 1
      ) rm ON true
      WHERE COALESCE(rm.m, o.k) = 'k0' AND o.v = 1 AND o.v = 2
    )
  )
  SELECT bf.a, sum(o.v)::bigint AS sv
  FROM base_facts bf
  INNER JOIN LATERAL (
    SELECT it.k, it.v FROM jsonb_to_recordset(bf.items) AS it(k text, v int) WHERE it.v IS NOT NULL
  ) o ON true
  GROUP BY bf.a
  UNION ALL
  SELECT bf.a, count(*)::bigint
  FROM base_facts bf
  INNER JOIN LATERAL (
    SELECT it.k, it.v FROM jsonb_to_recordset(bf.items) AS it(k text, v int) WHERE it.v IS NOT NULL
  ) o ON true
  GROUP BY bf.a
  $q$, 0
);

-- Neon Bug 1: CHECK (jsonb_typeof(...) = 'array') does NOT prove jsonb_to_recordset() cannot raise (22023 / 22P02).
-- Both directions: (a) bad rows outside range must NOT raise; (b) MATERIALIZED CTE with bad row MUST still raise.
CREATE TEMP TABLE facts_jrs_chk (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb NOT NULL, items jsonb,
  CONSTRAINT facts_jrs_arr_chk CHECK (jsonb_typeof(items->'entries') = 'array'));
INSERT INTO facts_jrs_chk SELECT g, 1 + (g % 20), DATE '2025-08-01', '{"m1":5.0}'::jsonb, '{"entries":[{"cat":"raw_a","sub":"raw_s1","score":7.0}]}'::jsonb FROM generate_series(1, 2000) g;
INSERT INTO facts_jrs_chk VALUES (9997, 1, DATE '2020-01-01', '{"m1":5.0}'::jsonb, '{"entries":[123]}'::jsonb), (9998, 1, DATE '2020-01-01', '{"m1":5.0}'::jsonb, '{"entries":[{"cat":"raw_a","sub":"raw_s1","score":"bad"}]}'::jsonb);
CREATE INDEX facts_jrs_chk_col ON facts_jrs_chk USING sift_col (id, entity_id, event_date, doc, items) WITH (paths = 'doc.* float8, items.entries[]{cat astext, sub astext, score float8}');
ANALYZE facts_jrs_chk;
SET LOCAL seq_page_cost = 1000;

SELECT tc, pg_temp.err_state(q, false) AS pg_err, pg_temp.err_state(q, true) AS sift_err, pg_temp.err_state(q, false) = pg_temp.err_state(q, true) AS parity_ok
FROM (VALUES
  ('jrs_chk_bad_outside_range', $q$
    SELECT p.period, d.key, count(*) AS cnt FROM facts_jrs_chk f
    JOIN (SELECT period, rng FROM periods_sub WHERE period = 'p1' OFFSET 0) p ON f.event_date <@ p.rng JOIN entities e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
    WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items['entries']) AS o(cat text, sub text, score float)
      LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[] AND lm.entity_kind = e.kind AND lm.cat = o.cat AND lm.sub = o.sub LIMIT 1) rm ON true
      WHERE COALESCE(rm.mapped_cat, o.cat) = 'cat_a')
    GROUP BY p.period, d.key ORDER BY p.period, d.key
  $q$),
  ('jrs_chk_mat_cte_22023', $q$
    WITH c AS MATERIALIZED (SELECT f.id, o.score FROM facts_jrs_chk f CROSS JOIN LATERAL jsonb_to_recordset(f.items->'entries') AS o(cat text, sub text, score float))
    SELECT count(*) FROM c WHERE id < 0 UNION ALL SELECT count(*) FROM c
  $q$),
  ('jrs_chk_mat_cte_22P02', $q$
    WITH c AS MATERIALIZED (SELECT f.id, o.score FROM facts_jrs_chk f CROSS JOIN LATERAL jsonb_to_recordset(f.items->'entries') AS o(cat text, sub text, score float) WHERE f.id <> 9997)
    SELECT count(*) FROM c WHERE id < 0 UNION ALL SELECT count(*) FROM c
  $q$)
) AS v(tc, q);

-- Neon Bug 2: post-OJ non-strict WHERE filter on LEFT JOIN dim & ANTI JOIN beside EXISTS(jsonb_array_elements_text), test_dim & keyed_dim, F2 & F1.
CREATE TEMP TABLE excl (id int PRIMARY KEY, flag text);
INSERT INTO excl SELECT g, 'bad' FROM generate_series(9000, 9998) g;
CREATE TEMP TABLE facts_lj (id int PRIMARY KEY, entity_id int NOT NULL, doc jsonb NOT NULL, tags jsonb NOT NULL);
INSERT INTO facts_lj SELECT g, 1 + (g % 20), '{"m1":5.0}'::jsonb, '["raw_a"]'::jsonb FROM generate_series(1, 2000) g;
INSERT INTO facts_lj VALUES (9998, 1, '{"m1":5.0}'::jsonb, '"not_an_array"'::jsonb);
CREATE INDEX facts_lj_f2_col ON facts_lj USING sift_col (id, entity_id, doc, tags) WITH (paths = 'doc.* float8, tags[] astext');
SET sift.test_create_format1 = on;
CREATE TEMP TABLE facts_lj_f1 (id int PRIMARY KEY, entity_id int NOT NULL, doc jsonb NOT NULL, tags jsonb NOT NULL);
INSERT INTO facts_lj_f1 SELECT * FROM facts_lj;
CREATE INDEX facts_lj_f1_col ON facts_lj_f1 USING sift_col (id, entity_id, doc, tags) WITH (paths = 'doc.* float8, tags[] astext');
SET sift.test_create_format1 = off;
ANALYZE excl, facts_lj, facts_lj_f1;

SELECT tc, pg_temp.err_state(q, false) AS pg_err, pg_temp.err_state(q, true) AS sift_err,
       (SELECT parity_ok FROM pg_temp.check_case(tc, q, min_aggs)) AS parity_ok, (SELECT plan_ok FROM pg_temp.check_case(tc, q, min_aggs)) AS plan_ok
FROM (VALUES
  ('left_join_post_oj_coalesce_f2', 1, $q$
    SELECT d.key, count(*) AS cnt FROM facts_lj f JOIN entities e ON e.id = f.entity_id LEFT JOIN excl b ON b.id = f.id CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
    WHERE COALESCE(b.flag, 'ok') = 'ok' AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) AS t(tag)
      LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[] AND lm.entity_kind = e.kind AND lm.cat = t.tag AND lm.sub = 'raw_s1' LIMIT 1) rm ON true
      WHERE COALESCE(rm.mapped_cat, t.tag) = 'cat_a') GROUP BY d.key ORDER BY d.key
  $q$),
  ('left_join_post_oj_keyed_f2', 0, $q$
    SELECT d.key, count(*) AS cnt FROM facts_lj f JOIN entities e ON e.id = f.entity_id LEFT JOIN excl b ON b.id = f.id CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
    WHERE COALESCE(b.flag, 'ok') = 'ok' AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) AS t(tag)
      LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[] AND lm.entity_kind = e.kind AND lm.cat = t.tag LIMIT 1) rm ON true
      WHERE COALESCE(rm.mapped_cat, t.tag) = 'cat_a') GROUP BY d.key ORDER BY d.key
  $q$),
  ('anti_join_excl_f2', 1, $q$
    SELECT d.key, count(*) AS cnt FROM facts_lj f JOIN entities e ON e.id = f.entity_id LEFT JOIN excl b ON b.id = f.id CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
    WHERE b.id IS NULL AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) AS t(tag)
      LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[] AND lm.entity_kind = e.kind AND lm.cat = t.tag AND lm.sub = 'raw_s1' LIMIT 1) rm ON true
      WHERE COALESCE(rm.mapped_cat, t.tag) = 'cat_a') GROUP BY d.key ORDER BY d.key
  $q$),
  ('left_join_post_oj_coalesce_f1', 0, $q$
    SELECT d.key, count(*) AS cnt FROM facts_lj_f1 f JOIN entities e ON e.id = f.entity_id LEFT JOIN excl b ON b.id = f.id CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
    WHERE COALESCE(b.flag, 'ok') = 'ok' AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) AS t(tag)
      LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[] AND lm.entity_kind = e.kind AND lm.cat = t.tag AND lm.sub = 'raw_s1' LIMIT 1) rm ON true
      WHERE COALESCE(rm.mapped_cat, t.tag) = 'cat_a') GROUP BY d.key ORDER BY d.key
  $q$)
) AS v(tc, min_aggs, q);

-- Neon dim_guard test_dims 1 & 2: INNER dropping dim after raising test_dim (F2 sift_col & sift_table) and two EXISTS test_dims (both orders, F2 & F1).
CREATE TEMP TABLE other_dim (id int PRIMARY KEY); INSERT INTO other_dim SELECT g FROM generate_series(1, 2000) g UNION ALL SELECT g FROM generate_series(10000, 14000) g;
CREATE TABLE facts_lj_tbl (LIKE facts_lj) USING sift_table WITH (autovacuum_enabled = false);
DO $$ BEGIN PERFORM sift.table_set_option('facts_lj_tbl', 'paths', 'doc.* float8, tags[] astext'); INSERT INTO facts_lj_tbl SELECT * FROM facts_lj; PERFORM sift.table_maintain('facts_lj_tbl'); END $$;
CREATE TEMP TABLE facts_2td (id int PRIMARY KEY, entity_id int NOT NULL, doc jsonb NOT NULL, tags1 jsonb NOT NULL, tags2 jsonb NOT NULL);
INSERT INTO facts_2td SELECT g, 1 + (g % 20), '{"m1":5.0}'::jsonb, '["raw_a"]'::jsonb, '["raw_a"]'::jsonb FROM generate_series(1, 2000) g; INSERT INTO facts_2td VALUES (9998, 1, '{"m1":5.0}'::jsonb, '"not_an_array"'::jsonb, '["raw_b"]'::jsonb);
CREATE INDEX facts_2td_f2_col ON facts_2td USING sift_col (id, entity_id, doc, tags1, tags2) WITH (paths = 'doc.* float8, tags1[] astext, tags2[] astext');
SET sift.test_create_format1 = on; CREATE TEMP TABLE facts_2td_f1 (LIKE facts_2td); INSERT INTO facts_2td_f1 SELECT * FROM facts_2td; CREATE INDEX facts_2td_f1_col ON facts_2td_f1 USING sift_col (id, entity_id, doc, tags1, tags2) WITH (paths = 'doc.* float8, tags1[] astext, tags2[] astext'); SET sift.test_create_format1 = off; ANALYZE other_dim, facts_lj_tbl, facts_2td, facts_2td_f1;
SELECT tc, pg_temp.err_state(q, false) AS pg_err, pg_temp.err_state(q, true) AS sift_err, pg_temp.err_state(q, false) = pg_temp.err_state(q, true) AS parity_ok
FROM (VALUES
  ('inner_drop_after_td_f2_col', $q$SELECT d.key, count(*) FROM facts_lj f JOIN entities e ON e.id = f.entity_id JOIN other_dim o ON o.id = f.id CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value) WHERE EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) AS t(tag) LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[] AND lm.entity_kind = e.kind AND lm.cat = t.tag AND lm.sub = 'raw_s1' LIMIT 1) rm ON true WHERE COALESCE(rm.mapped_cat, t.tag) = 'cat_a') GROUP BY d.key ORDER BY d.key$q$),
  ('inner_drop_after_td_f2_tbl', $q$SELECT d.key, count(*) FROM facts_lj_tbl f JOIN entities e ON e.id = f.entity_id JOIN other_dim o ON o.id = f.id CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value) WHERE EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) AS t(tag) LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[] AND lm.entity_kind = e.kind AND lm.cat = t.tag AND lm.sub = 'raw_s1' LIMIT 1) rm ON true WHERE COALESCE(rm.mapped_cat, t.tag) = 'cat_a') GROUP BY d.key ORDER BY d.key$q$),
  ('two_td_12_f2', $q$SELECT d.key, count(*) FROM facts_2td f JOIN entities e ON e.id = f.entity_id CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value) WHERE EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags1) AS t(tag) LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[] AND lm.entity_kind = e.kind AND lm.cat = t.tag AND lm.sub = 'raw_s1' LIMIT 1) rm ON true WHERE COALESCE(rm.mapped_cat, t.tag) = 'cat_a') AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags2) AS t(tag) LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[] AND lm.entity_kind = e.kind AND lm.cat = t.tag AND lm.sub = 'raw_s1' LIMIT 1) rm ON true WHERE COALESCE(rm.mapped_cat, t.tag) = 'cat_a') GROUP BY d.key ORDER BY d.key$q$),
  ('two_td_21_f2', $q$SELECT d.key, count(*) FROM facts_2td f JOIN entities e ON e.id = f.entity_id CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value) WHERE EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags2) AS t(tag) LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[] AND lm.entity_kind = e.kind AND lm.cat = t.tag AND lm.sub = 'raw_s1' LIMIT 1) rm ON true WHERE COALESCE(rm.mapped_cat, t.tag) = 'cat_a') AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags1) AS t(tag) LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[] AND lm.entity_kind = e.kind AND lm.cat = t.tag AND lm.sub = 'raw_s1' LIMIT 1) rm ON true WHERE COALESCE(rm.mapped_cat, t.tag) = 'cat_a') GROUP BY d.key ORDER BY d.key$q$),
  ('two_td_12_f1', $q$SELECT d.key, count(*) FROM facts_2td_f1 f JOIN entities e ON e.id = f.entity_id CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value) WHERE EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags1) AS t(tag) LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[] AND lm.entity_kind = e.kind AND lm.cat = t.tag AND lm.sub = 'raw_s1' LIMIT 1) rm ON true WHERE COALESCE(rm.mapped_cat, t.tag) = 'cat_a') AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags2) AS t(tag) LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[] AND lm.entity_kind = e.kind AND lm.cat = t.tag AND lm.sub = 'raw_s1' LIMIT 1) rm ON true WHERE COALESCE(rm.mapped_cat, t.tag) = 'cat_a') GROUP BY d.key ORDER BY d.key$q$),
  ('two_td_21_f1', $q$SELECT d.key, count(*) FROM facts_2td_f1 f JOIN entities e ON e.id = f.entity_id CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value) WHERE EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags2) AS t(tag) LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[] AND lm.entity_kind = e.kind AND lm.cat = t.tag AND lm.sub = 'raw_s1' LIMIT 1) rm ON true WHERE COALESCE(rm.mapped_cat, t.tag) = 'cat_a') AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags1) AS t(tag) LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[] AND lm.entity_kind = e.kind AND lm.cat = t.tag AND lm.sub = 'raw_s1' LIMIT 1) rm ON true WHERE COALESCE(rm.mapped_cat, t.tag) = 'cat_a') GROUP BY d.key ORDER BY d.key$q$)
) AS v(tc, q);

ROLLBACK;
