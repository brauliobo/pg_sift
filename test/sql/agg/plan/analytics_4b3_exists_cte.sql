-- Track 4B / Worker 3: unconditional-reader CTE inlining (4B-3A) and joininfo-correlated
-- EXISTS test_dim (4B-2C, 4B-3C, 4B-3D), plus error-parity and F1 parity checks.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.agg_force = off;
SET sift.test_create_format1 = off;

CREATE SCHEMA t4b3;
SET search_path = t4b3, sift, public;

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

CREATE TABLE label_maps (
  entity_kind text NOT NULL,
  src_cat     text NOT NULL,
  src_sub     text NOT NULL,
  mapped_cat  text,
  mapped_sub  text,
  scope_id    int
) WITH (autovacuum_enabled = false);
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
  items       jsonb,
  CONSTRAINT facts_entries_arr_chk CHECK (jsonb_typeof(items->'entries') = 'array')
) WITH (fillfactor = 40, autovacuum_enabled = false);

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
  jsonb_build_object(
    'overall', CASE WHEN g % 5 = 0 THEN 10 ELSE 6 + (g % 5) END,
    'metric_a', 7 + (g % 4),
    'metric_a_sub', 8
  ),
  CASE WHEN g % 3 = 0
       THEN '[{"kind":"m","body":"ok"},{"kind":"u","body":"hi"}]'::jsonb
       ELSE '[{"kind":"u","body":"hi"}]'::jsonb END,
  CASE WHEN g % 17 = 0
       THEN NULL
       WHEN g % 2 = 0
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
  id, entity_id, src_id, prod_id, event_date, deleted_at, updated_at,
  region_code, comp, kind, doc, notes, items
) WITH (
  key_order = 'entity_id, event_date',
  paths = 'doc.* float8, notes[]{kind text}, items.lang astext, items.mapped astext, items.entries[]{cat astext, sub astext, pol astext, score float8}',
  buckets = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]'
);
CREATE INDEX facts_btree ON facts (entity_id, event_date, deleted_at);
VACUUM ANALYZE entities, entity_clusters, label_maps, facts;

CREATE FUNCTION check_case(case_id text, sql_text text)
RETURNS TABLE(
  id text,
  plan_ok boolean,
  parity_ok boolean,
  has_facts_sift_agg boolean,
  bad_nodes text
) LANGUAGE plpgsql AS $$
DECLARE
  plan_json jsonb;
  pg_res    jsonb;
  sift_res  jsonb;
  bad_arr   text[];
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
    coalesce(bool_or((n->>'Custom Plan Provider' = 'Sift Aggregate' AND n->>'Index' = 'facts_col')
                     OR n->>'Custom Plan Provider' = 'Sift Two-Level Aggregate'), false),
    array_agg(DISTINCT coalesce(n->>'Custom Plan Provider', n->>'Node Type') || coalesce('(' || coalesce(n->>'Index', n->>'Relation Name', n->>'CTE Name') || ')', ''))
      FILTER (WHERE
        (n->>'Relation Name' = 'facts' AND coalesce(n->>'Custom Plan Provider', '') <> 'Sift Aggregate')
        OR (n->>'Custom Plan Provider' = 'Sift Aggregate' AND n->>'Index' = 'entities_col')
        OR (n->>'Node Type' = 'CTE Scan' AND (n->>'CTE Name') IN ('base_facts', 'mapped_rows'))
      )
  INTO has_facts_sift_agg, bad_arr
  FROM nodes;

  id        := case_id;
  parity_ok := (pg_res IS NOT DISTINCT FROM sift_res);
  bad_nodes := coalesce(array_to_string(bad_arr, ', '), '');
  plan_ok   := has_facts_sift_agg AND (bad_arr IS NULL OR cardinality(bad_arr) = 0);
  RETURN NEXT;
END;
$$;

CREATE FUNCTION err_state(sql_text text, sift_on bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  dummy jsonb;
BEGIN
  PERFORM set_config('sift.enable_agg', CASE WHEN sift_on THEN 'on' ELSE 'off' END, true);
  EXECUTE format('SELECT coalesce(jsonb_agg(t ORDER BY t::text), ''[]''::jsonb) FROM (%s) t', sql_text) INTO dummy;
  RETURN 'ok';
EXCEPTION WHEN OTHERS THEN
  RETURN SQLSTATE;
END;
$$;

CREATE FUNCTION has_cte_scan(sql_text text, cte_name text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
  ln text;
  found bool := false;
BEGIN
  PERFORM set_config('sift.enable_agg', 'on', true);
  FOR ln IN EXECUTE 'EXPLAIN (COSTS OFF) ' || sql_text LOOP
    IF ln ~ ('CTE Scan on ' || cte_name || '\M') THEN
      found := true;
    END IF;
  END LOOP;
  RETURN found;
END;
$$;

-- 1. 4B-2C: joininfo-correlated EXISTS beside jsonb_each (with nullable items)
SELECT * FROM check_case('4B-2C_exists_mapped_cat', $$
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
  JOIN entities e ON e.id = f.entity_id
  JOIN periods p ON f.event_date <@ p.range
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND f.event_date >= '2024-07-01' AND f.event_date <= '2026-06-30'
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
    AND EXISTS (
      SELECT 1 FROM LATERAL (
        SELECT CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat, o.pol
        FROM LATERAL (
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
      ) m WHERE m.cat = 'cat_1'
    )
  GROUP BY p.period, split_part(r.key, '_', 1)
$$);

-- 2. 4B-3A, 4B-3C, 4B-3D: 3-arm UNION ALL CTEs
CREATE TEMP TABLE cte_queries (id text, q text);
INSERT INTO cte_queries
SELECT v[1], format($sql$
  WITH periods AS (
    SELECT * FROM (VALUES
      ('cur',  daterange('2025-07-01', '2026-06-30', '[]')),
      ('prev', daterange('2024-07-01', '2025-06-30', '[]'))
    ) AS p(period, range)
  ),
  base_facts AS (
    SELECT f.*, p.period AS bucket_period, e.kind AS entity_kind
    FROM facts f
    JOIN periods p ON f.event_date <@ p.range
    JOIN entities e ON e.id = f.entity_id
    WHERE f.deleted_at IS NULL
      AND f.event_date >= '2024-07-01' AND f.event_date <= '2026-06-30'
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
      %s
  ),
  mapped_rows AS MATERIALIZED (
    SELECT bf.id, bf.entity_id, bf.bucket_period,
           CASE WHEN jsonb_exists(bf.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(bf.items, 'mapped') THEN o.src_sub ELSE rm.mapped_sub END AS sub,
           o.pol, o.score
    FROM base_facts bf
    CROSS JOIN LATERAL (
      SELECT cat AS src_cat, sub AS src_sub, pol, score
      FROM jsonb_to_recordset(bf.items -> 'entries') AS o(cat text, sub text, pol text, score float8)
      WHERE o.score IS NOT NULL
    ) o
    LEFT JOIN LATERAL (
      SELECT lm.mapped_cat, lm.mapped_sub FROM label_maps lm
      WHERE lm.scope_id IS NULL AND lm.mapped_cat IS NOT NULL
        AND lm.entity_kind = bf.entity_kind AND lm.src_cat = o.src_cat AND lm.src_sub = o.src_sub
        AND NOT jsonb_exists(bf.items, 'mapped')
      LIMIT 1
    ) rm ON true
    WHERE CASE WHEN jsonb_exists(bf.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END IS NOT NULL
  ),
  mapped_agg AS (
    SELECT id, entity_id, bucket_period, cat, sub, %s(score) AS score, count(id) AS cnt
    FROM mapped_rows GROUP BY id, entity_id, bucket_period, cat, sub
    UNION ALL
    SELECT id, entity_id, bucket_period, cat, NULL::text AS sub, %s(score) AS score, count(id) AS cnt
    FROM mapped_rows GROUP BY id, entity_id, bucket_period, cat
    UNION ALL
    SELECT bf.id, bf.entity_id, bf.bucket_period, NULL::text AS cat, NULL::text AS sub, %s(o.score) AS score, count(bf.id) AS cnt
    FROM base_facts bf
    CROSS JOIN LATERAL (
      SELECT cat AS src_cat, sub AS src_sub, pol, score
      FROM jsonb_to_recordset(bf.items -> 'entries') AS o(cat text, sub text, pol text, score float8)
      WHERE o.score IS NOT NULL
    ) o
    GROUP BY bf.id, bf.entity_id, bf.bucket_period
  )
  SELECT coalesce(cat, 'overall') AS cat, sub, bucket_period,
         round(%s(score)::numeric, 4) AS val,
         count(DISTINCT id) AS n
  FROM mapped_agg
  GROUP BY coalesce(cat, 'overall'), sub, bucket_period
$sql$, v[2], v[3], v[3], v[3], v[3])
FROM (VALUES
  (ARRAY['4B-3A_cte_score_10', 'AND ((f.doc ->> ''overall'')::float8 = 10)', 'max']),
  (ARRAY['4B-3C_cte_mapped_cat', 'AND EXISTS (SELECT 1 FROM LATERAL (SELECT CASE WHEN jsonb_exists(f.items, ''mapped'') THEN o2.src_cat ELSE rm2.mapped_cat END AS cat, o2.pol FROM LATERAL (SELECT cat AS src_cat, sub AS src_sub, pol, score FROM jsonb_to_recordset(f.items -> ''entries'') AS o2(cat text, sub text, pol text, score float8) WHERE o2.score IS NOT NULL) o2 LEFT JOIN LATERAL (SELECT lm2.mapped_cat FROM label_maps lm2 WHERE lm2.scope_id IS NULL AND lm2.mapped_cat IS NOT NULL AND lm2.entity_kind = e.kind AND lm2.src_cat = o2.src_cat AND lm2.src_sub = o2.src_sub AND NOT jsonb_exists(f.items, ''mapped'') LIMIT 1) rm2 ON true) m WHERE m.cat = ''cat_1'')', 'max']),
  (ARRAY['4B-3D_cte_mapped_cat_pol', 'AND EXISTS (SELECT 1 FROM LATERAL (SELECT CASE WHEN jsonb_exists(f.items, ''mapped'') THEN o2.src_cat ELSE rm2.mapped_cat END AS cat, o2.pol FROM LATERAL (SELECT cat AS src_cat, sub AS src_sub, pol, score FROM jsonb_to_recordset(f.items -> ''entries'') AS o2(cat text, sub text, pol text, score float8) WHERE o2.score IS NOT NULL) o2 LEFT JOIN LATERAL (SELECT lm2.mapped_cat FROM label_maps lm2 WHERE lm2.scope_id IS NULL AND lm2.mapped_cat IS NOT NULL AND lm2.entity_kind = e.kind AND lm2.src_cat = o2.src_cat AND lm2.src_sub = o2.src_sub AND NOT jsonb_exists(f.items, ''mapped'') LIMIT 1) rm2 ON true) m WHERE m.cat = ''cat_1'' AND m.pol = ''pos'')', 'max'])
) AS t(v);

-- Isolate 4B-3A from 4B-1A (bitmap/index cut probe) by disabling bitmap/index scans for the 4B-3A block
BEGIN;
SET LOCAL enable_bitmapscan = off;
SET LOCAL enable_indexscan = off;
SELECT c.* FROM cte_queries q, LATERAL check_case(q.id, q.q) c WHERE q.id = '4B-3A_cte_score_10';
COMMIT;
SELECT c.* FROM cte_queries q, LATERAL check_case(q.id, q.q) c WHERE q.id <> '4B-3A_cte_score_10' ORDER BY c.id;

-- 2b. Direct avg(float8) readers retain the CTE under raising filters.
BEGIN;
SET LOCAL enable_bitmapscan = off;
SET LOCAL enable_indexscan = off;
SELECT left(id, 5) || '_f8_' || variant AS tc,
       has_cte_scan(avg_query, 'base_facts') AS keeps_cte,
       (SELECT parity_ok FROM check_case(id, avg_query)) AS parity_ok
FROM cte_queries
CROSS JOIN (VALUES ('direct', 'avg(o.score)'), ('guard', 'avg(o.score + o.score)')) AS args(variant, arg)
CROSS JOIN LATERAL (SELECT replace(replace(q, 'max(', 'avg('), 'avg(o.score)', arg) AS avg_query) AS avg
WHERE id IN ('4B-3A_cte_score_10', '4B-3C_cte_mapped_cat')
ORDER BY tc;
COMMIT;

-- 3. Soundness & error-parity checks
BEGIN;
SET LOCAL enable_bitmapscan = off;
SET LOCAL enable_indexscan = off;
UPDATE facts SET doc = '{"overall":"bad_num","metric_a":8}'::jsonb
WHERE id = (SELECT id FROM facts WHERE deleted_at IS NULL AND entity_id = 1 LIMIT 1);

-- 3a. 4B-3A raising row inside cluster 1 (inlined) must raise 22P02 identically to PG
SELECT '4B-3A_err_parity' AS tc,
       NOT has_cte_scan(q, 'base_facts') AS inlined,
       err_state(q, false) AS pg_err,
       err_state(q, true) AS sift_err
FROM cte_queries WHERE id = '4B-3A_cte_score_10';

-- 3a2. Raising row with empty items ('entries': []) dropped by mapped_rows & Arm 3 LATERAL still raises 22P02 via Arm 3
UPDATE facts SET items = '{"lang":"en","entries":[]}'::jsonb
WHERE id = (SELECT id FROM facts WHERE deleted_at IS NULL AND entity_id = 1 LIMIT 1);
SELECT '4B-3A_empty_entries_err' AS tc,
       NOT has_cte_scan(q, 'base_facts') AS inlined,
       err_state(q, false) AS pg_err,
       err_state(q, true) AS sift_err
FROM cte_queries WHERE id = '4B-3A_cte_score_10';

-- 3a3. Empty dim parity: emptying outer-first dim (entities -> dim_empty_none) vs inner-only dim (entity_clusters -> SAGG_EMPTY_ALL)
SAVEPOINT sp_dim_empty;
DELETE FROM entity_clusters;
SELECT '4B-3A_empty_clusters_err' AS tc,
       err_state(q, false) AS pg_err,
       err_state(q, true) AS sift_err
FROM cte_queries WHERE id = '4B-3A_cte_score_10';
ROLLBACK TO SAVEPOINT sp_dim_empty;
DELETE FROM entities;
ANALYZE entities;
SELECT '4B-3A_empty_entities_parity' AS tc,
       err_state(q, false) = err_state(q, true) AS parity
FROM cte_queries WHERE id = '4B-3A_cte_score_10';
ROLLBACK TO SAVEPOINT sp_dim_empty;

-- 3b. Without an unconditional reader (LIMIT 0 on outer or filtered readers only), base_facts stays materialized
SELECT '4B-3A_no_uncond_mat' AS tc,
       has_cte_scan((SELECT q || ' LIMIT 0' FROM cte_queries WHERE id = '4B-3A_cte_score_10'), 'base_facts') AS keeps_cte,
       err_state((SELECT q || ' LIMIT 0' FROM cte_queries WHERE id = '4B-3A_cte_score_10'), false) AS pg_err,
       err_state((SELECT q || ' LIMIT 0' FROM cte_queries WHERE id = '4B-3A_cte_score_10'), true) AS sift_err;

-- 3c. Sibling raising expression blocks inlining of base_facts (no differing error)
SELECT '4B-3A_sibling_raise_mat' AS tc,
       has_cte_scan((SELECT q || ' UNION ALL SELECT ''x'', NULL, ''cur'', 1.0, count(*) FROM facts WHERE 1 / (src_id - src_id) = 1' FROM cte_queries WHERE id = '4B-3A_cte_score_10'), 'base_facts') AS keeps_cte,
       err_state((SELECT q || ' UNION ALL SELECT ''x'', NULL, ''cur'', 1.0, count(*) FROM facts WHERE 1 / (src_id - src_id) = 1' FROM cte_queries WHERE id = '4B-3A_cte_score_10'), false) AS pg_err,
       err_state((SELECT q || ' UNION ALL SELECT ''x'', NULL, ''cur'', 1.0, count(*) FROM facts WHERE 1 / (src_id - src_id) = 1' FROM cte_queries WHERE id = '4B-3A_cte_score_10'), true) AS sift_err;

-- 3d. Raising WHERE clause before joininfo EXISTS test_dim (non-JSONB div0 and JSONB cast) must raise identically to PG
SELECT '4B-2C_div0_before_exists' AS tc,
       err_state($$
         SELECT count(*)
         FROM facts f
         JOIN entities e ON e.id = f.entity_id
         CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
         WHERE f.deleted_at IS NULL
           AND 1 / (f.src_id - 1) >= 0
           AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
           AND EXISTS (
             SELECT 1 FROM LATERAL (
               SELECT CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat
               FROM LATERAL (SELECT cat AS src_cat, sub AS src_sub, score FROM jsonb_to_recordset(f.items -> 'entries') AS o(cat text, sub text, score float8) WHERE o.score IS NOT NULL) o
               LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE lm.scope_id IS NULL AND lm.mapped_cat IS NOT NULL AND lm.entity_kind = e.kind AND lm.src_cat = o.src_cat AND lm.src_sub = o.src_sub AND NOT jsonb_exists(f.items, 'mapped') LIMIT 1) rm ON true
             ) m WHERE m.cat = 'cat_1'
           )
       $$, false) AS pg_err,
       err_state($$
         SELECT count(*)
         FROM facts f
         JOIN entities e ON e.id = f.entity_id
         CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
         WHERE f.deleted_at IS NULL
           AND 1 / (f.src_id - 1) >= 0
           AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
           AND EXISTS (
             SELECT 1 FROM LATERAL (
               SELECT CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat
               FROM LATERAL (SELECT cat AS src_cat, sub AS src_sub, score FROM jsonb_to_recordset(f.items -> 'entries') AS o(cat text, sub text, score float8) WHERE o.score IS NOT NULL) o
               LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE lm.scope_id IS NULL AND lm.mapped_cat IS NOT NULL AND lm.entity_kind = e.kind AND lm.src_cat = o.src_cat AND lm.src_sub = o.src_sub AND NOT jsonb_exists(f.items, 'mapped') LIMIT 1) rm ON true
             ) m WHERE m.cat = 'cat_1'
           )
       $$, true) AS sift_err;

SELECT '4B-2C_jcast_before_exists' AS tc,
       err_state($$
         SELECT count(*)
         FROM facts f
         JOIN entities e ON e.id = f.entity_id
         CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
         WHERE f.deleted_at IS NULL
           AND (f.doc ->> 'overall')::float8 = 10
           AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
           AND EXISTS (
             SELECT 1 FROM LATERAL (
               SELECT CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat
               FROM LATERAL (SELECT cat AS src_cat, sub AS src_sub, score FROM jsonb_to_recordset(f.items -> 'entries') AS o(cat text, sub text, score float8) WHERE o.score IS NOT NULL) o
               LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE lm.scope_id IS NULL AND lm.mapped_cat IS NOT NULL AND lm.entity_kind = e.kind AND lm.src_cat = o.src_cat AND lm.src_sub = o.src_sub AND NOT jsonb_exists(f.items, 'mapped') LIMIT 1) rm ON true
             ) m WHERE m.cat = 'cat_1'
           )
       $$, false) AS pg_err,
       err_state($$
         SELECT count(*)
         FROM facts f
         JOIN entities e ON e.id = f.entity_id
         CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
         WHERE f.deleted_at IS NULL
           AND (f.doc ->> 'overall')::float8 = 10
           AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
           AND EXISTS (
             SELECT 1 FROM LATERAL (
               SELECT CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat
               FROM LATERAL (SELECT cat AS src_cat, sub AS src_sub, score FROM jsonb_to_recordset(f.items -> 'entries') AS o(cat text, sub text, score float8) WHERE o.score IS NOT NULL) o
               LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE lm.scope_id IS NULL AND lm.mapped_cat IS NOT NULL AND lm.entity_kind = e.kind AND lm.src_cat = o.src_cat AND lm.src_sub = o.src_sub AND NOT jsonb_exists(f.items, 'mapped') LIMIT 1) rm ON true
             ) m WHERE m.cat = 'cat_1'
           )
       $$, true) AS sift_err;

-- 3e. Regression: lateral_nonempty_rarg() NULL quals (no SIGSEGV), correlated outer filter, and empty uncorrelated SRFs
SELECT tc,
       has_cte_scan(q, 'c') AS keeps_cte,
       err_state(q, false) AS pg_err,
       err_state(q, true) AS sift_err
FROM (VALUES
  ('4B-3_lat_nowhere_no_segv', $$WITH c AS MATERIALIZED (SELECT id, entity_id FROM facts WHERE (doc ->> 'overall')::float8 = 10) SELECT count(*), max(l.kind) FROM c CROSS JOIN LATERAL (SELECT e.kind FROM entities e) l$$),
  ('4B-3_lat_outer_filter', $$WITH c AS MATERIALIZED (SELECT id, entity_id FROM facts WHERE (doc ->> 'overall')::float8 = 10) SELECT count(*) FROM c CROSS JOIN LATERAL (SELECT 1 FROM entities e WHERE c.id = 9000) l$$),
  ('4B-3_lat_empty_series', $$WITH c AS MATERIALIZED (SELECT id, entity_id FROM facts WHERE (doc ->> 'overall')::float8 = 10) SELECT count(*) FROM c CROSS JOIN LATERAL generate_series(1, 0) g$$),
  ('4B-3_lat_empty_unnest', $$WITH c AS MATERIALIZED (SELECT id, entity_id FROM facts WHERE (doc ->> 'overall')::float8 = 10) SELECT count(*) FROM c CROSS JOIN LATERAL unnest('{}'::int[]) u$$)
) AS v(tc, q);
ROLLBACK;

-- 3f. Regression: LEFT/RIGHT JOIN ... ON ... AND EXISTS(...) must preserve unmatched outer rows
SELECT tc,
       (SELECT parity_ok FROM check_case(tc, q)) AS parity_ok
FROM (VALUES
  ('4B-3_left_on_exists_plain', $$SELECT f.kind, count(*) AS cnt, count(e.id) AS matched FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value) LEFT JOIN entities e ON e.id = f.entity_id AND e.id <= 25 AND EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items -> 'entries') AS o(cat text) WHERE o.cat = 'cat_1') GROUP BY f.kind$$),
  ('4B-3_left_on_exists_dim', $$SELECT f.kind, count(*) AS cnt, count(e.id) AS matched FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value) LEFT JOIN entities e ON e.id = f.entity_id AND e.id <= 25 AND EXISTS (SELECT 1 FROM LATERAL (SELECT CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat FROM LATERAL (SELECT cat AS src_cat, sub AS src_sub, score FROM jsonb_to_recordset(f.items -> 'entries') AS o(cat text, sub text, score float8) WHERE o.score IS NOT NULL) o LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE lm.scope_id IS NULL AND lm.mapped_cat IS NOT NULL AND lm.entity_kind = e.kind AND lm.src_cat = o.src_cat AND lm.src_sub = o.src_sub AND NOT jsonb_exists(f.items, 'mapped') LIMIT 1) rm ON true) m WHERE m.cat = 'cat_1') GROUP BY f.kind$$),
  ('4B-3_right_on_exists', $$SELECT e.kind, count(*) AS cnt, count(f.id) AS matched FROM facts f RIGHT JOIN entities e ON e.id = f.entity_id AND e.id <= 25 AND EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items -> 'entries') AS o(cat text) WHERE o.cat = 'cat_1') GROUP BY e.kind$$)
) AS v(tc, q);

-- 3g. Regression: true jint (int8 leaf) and JSON member join keys inside EXISTS / main-dim (multi-batch > 2048 rows)
CREATE TABLE facts_jint (id int PRIMARY KEY, kind text, doc jsonb, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO facts_jint
SELECT g, CASE WHEN g % 2 = 0 THEN 'k1' ELSE 'k2' END,
       jsonb_build_object('n', 1 + (g % 50), 'm', 6 + (g % 5)),
       jsonb_build_object('entries', jsonb_build_array(jsonb_build_object('cat', 'cat_1', 'score', 1 + (g % 50))))
FROM generate_series(1, 2500) g;
CREATE INDEX facts_jint_col ON facts_jint USING sift_col (id, kind, doc, items)
  WITH (paths = 'doc.n int8, doc.m float8, items.entries[]{cat astext, score float8}');
VACUUM ANALYZE facts_jint;

SELECT tc,
       (SELECT parity_ok FROM check_case(tc, q)) AS parity_ok
FROM (VALUES
  ('4B-3_exists_jint_key', $$SELECT f.kind, count(*) AS cnt FROM facts_jint f CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value) WHERE EXISTS (SELECT 1 FROM LATERAL jsonb_to_recordset(f.items -> 'entries') AS o(cat text, score float8) LEFT JOIN LATERAL (SELECT e.kind FROM entities e WHERE e.id = (f.doc ->> 'n')::int8 LIMIT 1) rm ON true WHERE rm.kind = 'type_a') GROUP BY f.kind$$),
  ('4B-3_exists_jmember_key', $$SELECT f.kind, count(*) AS cnt FROM facts_jint f CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value) WHERE EXISTS (SELECT 1 FROM LATERAL jsonb_to_recordset(f.items -> 'entries') AS o(cat text, score float8) LEFT JOIN LATERAL (SELECT e.kind FROM entities e WHERE e.id = (f.items #>> '{entries,0,score}')::int4 LIMIT 1) rm ON true WHERE rm.kind = 'type_a') GROUP BY f.kind$$),
  ('4B-3_exists_main_jint_key', $$SELECT f.kind, count(*) AS cnt FROM facts_jint f JOIN entities e ON e.id = (f.doc ->> 'n')::int8 CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value) WHERE EXISTS (SELECT 1 FROM LATERAL jsonb_to_recordset(f.items -> 'entries') AS o(cat text, score float8) LEFT JOIN LATERAL (SELECT lm.mapped_cat FROM label_maps lm WHERE lm.entity_kind = e.kind AND lm.src_cat = o.cat LIMIT 1) rm ON true WHERE rm.mapped_cat IS NOT NULL) GROUP BY f.kind$$)
) AS v(tc, q);

-- 4. Format 1 correctness / no-crash parity check
SET sift.test_create_format1 = on;
CREATE TABLE facts_f1 (LIKE facts) WITH (autovacuum_enabled = false);
INSERT INTO facts_f1 SELECT * FROM facts;
CREATE INDEX facts_f1_col ON facts_f1 USING sift_col (
  id, entity_id, src_id, prod_id, event_date, deleted_at, updated_at,
  region_code, comp, kind, doc, notes, items
) WITH (
  paths = 'doc.* float8, notes[]{kind text}, items.lang astext, items.mapped astext, items.entries[]{cat astext, sub astext, pol astext, score float8}'
);
VACUUM ANALYZE facts_f1;

SELECT id, parity_ok FROM check_case('4B-2C_f1_parity', $$
  SELECT e.kind, count(*) AS n
  FROM facts_f1 f
  JOIN entities e ON e.id = f.entity_id
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.deleted_at IS NULL
    AND f.event_date >= '2024-07-01' AND f.event_date <= '2026-06-30'
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1))
    AND EXISTS (
      SELECT 1 FROM LATERAL (
        SELECT CASE WHEN jsonb_exists(f.items, 'mapped') THEN o.src_cat ELSE rm.mapped_cat END AS cat
        FROM LATERAL (
          SELECT cat AS src_cat, sub AS src_sub, score
          FROM jsonb_to_recordset(f.items -> 'entries') AS o(cat text, sub text, score float8)
          WHERE o.score IS NOT NULL
        ) o
        LEFT JOIN LATERAL (
          SELECT lm.mapped_cat FROM label_maps lm
          WHERE lm.scope_id IS NULL AND lm.mapped_cat IS NOT NULL
            AND lm.entity_kind = e.kind AND lm.src_cat = o.src_cat AND lm.src_sub = o.src_sub
            AND NOT jsonb_exists(f.items, 'mapped')
          LIMIT 1
        ) rm ON true
      ) m WHERE m.cat = 'cat_1'
    )
  GROUP BY e.kind
$$);

RESET sift.test_create_format1;
\pset format unaligned

BEGIN;
SET LOCAL sift.agg_force = on;
CREATE TEMP TABLE mixed_facts (id int, bucket int, payload jsonb, score float8);
INSERT INTO mixed_facts VALUES (1, 1, '{"v":10}', 1e308), (2, 1, '{"v":10}', 1e308), (3, 1, '{"v":"invalid"}', 0);
ANALYZE mixed_facts;
CREATE INDEX ON mixed_facts USING sift_col (id, bucket, payload, score) WITH (paths = 'payload.v float8');

SELECT $q$
  WITH base_facts AS (
    SELECT bucket, score FROM mixed_facts WHERE (payload->>'v')::float8 = 10
  ), mapped_items AS MATERIALIZED (SELECT bucket, score FROM base_facts)
  SELECT avg(f.score) FROM base_facts f GROUP BY f.bucket
  UNION ALL
  SELECT avg(score) FROM mapped_items GROUP BY bucket
$q$ AS mixed_float_query \gset

SET LOCAL enable_hashagg = on;
SELECT has_cte_scan(:'mixed_float_query', 'base_facts') AS keeps_cte,
       err_state(:'mixed_float_query', false) AS pg_state,
       err_state(:'mixed_float_query', true) AS sift_state;
SET LOCAL enable_hashagg = off;
SELECT has_cte_scan(:'mixed_float_query', 'base_facts') AS keeps_cte,
       err_state(:'mixed_float_query', false) AS pg_state,
       err_state(:'mixed_float_query', true) AS sift_state;

CREATE TEMP TABLE pa_facts (id int, bucket int, score float8, tag text);
INSERT INTO pa_facts VALUES (1, 1, 1, '1'), (2, 1, 2, 'bad');
ANALYZE pa_facts;
CREATE INDEX ON pa_facts USING sift_col (id, bucket, score, tag);

CREATE FUNCTION pg_temp.barrier_state(q text, enabled bool) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  PERFORM set_config('sift.enable_agg', enabled::text, true);
  EXECUTE q;
  RETURN '00000';
EXCEPTION WHEN data_exception THEN
  RETURN SQLSTATE;
END $$;

CREATE TEMP TABLE barrier_cases AS
SELECT * FROM (VALUES
  (1, 'float rollup', 'base_facts', 'mapped_items', $q$
    WITH base_facts AS (
      SELECT bucket, score FROM mixed_facts WHERE (payload->>'v')::float8 = 10
    ), mapped_items AS (SELECT bucket, score FROM base_facts)
    SELECT avg(score) FROM mapped_items GROUP BY bucket
    UNION ALL SELECT avg(score) FROM mapped_items GROUP BY bucket
    UNION ALL SELECT count(*)::float8 FROM base_facts
  $q$),
  (2, 'post-aggregate division', 'base', 'mapped', $q$
    WITH base AS (SELECT id, bucket, score FROM pa_facts WHERE tag::int > 0),
         mapped AS (SELECT id, bucket, score FROM base)
    SELECT 1 / count(*) FROM mapped WHERE id < 0
    UNION ALL SELECT count(*) FROM mapped
    UNION ALL SELECT count(*) FROM base
  $q$),
  (3, 'ranking filter', 'base', 'mapped', $q$
    WITH base AS (
      SELECT id, bucket, score FROM pa_facts WHERE bucket IN (
        SELECT bucket FROM (
          SELECT bucket, row_number() OVER (ORDER BY bucket) AS rn, sum(tag::int) AS total
          FROM pa_facts GROUP BY bucket
        ) ranked WHERE rn = 1 AND total > 0
      )
    ), mapped AS (SELECT id, bucket, score FROM base)
    SELECT 1 / count(*) FROM mapped WHERE id < 0
    UNION ALL SELECT count(*) FROM mapped
    UNION ALL SELECT count(*) FROM base
  $q$),
  (4, 'post-aggregate scalar subquery', 'base', 'mapped', $q$
    WITH base AS (SELECT id, bucket, score FROM pa_facts WHERE tag::int > 0),
         mapped AS (SELECT id, bucket, score FROM base)
    SELECT (1 / (SELECT 0))::bigint, count(*) FROM mapped
    UNION ALL SELECT 0, count(*) FROM mapped
    UNION ALL SELECT 0, count(*) FROM base
  $q$)
) AS cases(n, label, source, barrier, q);

INSERT INTO barrier_cases
SELECT 5, 'materialized float rollup', source, barrier, replace(q, 'mapped_items AS (', 'mapped_items AS MATERIALIZED (')
FROM barrier_cases WHERE n = 1;

SET LOCAL enable_hashagg = on;
SELECT label, has_cte_scan(q, source) AS source_scan, has_cte_scan(q, barrier) AS barrier_scan,
       pg_temp.barrier_state(q, false) AS pg_state, pg_temp.barrier_state(q, true) AS sift_state
FROM barrier_cases ORDER BY n;
SET LOCAL enable_hashagg = off;
SELECT label, has_cte_scan(q, source) AS source_scan, has_cte_scan(q, barrier) AS barrier_scan,
       pg_temp.barrier_state(q, false) AS pg_state, pg_temp.barrier_state(q, true) AS sift_state
FROM barrier_cases ORDER BY n;
ROLLBACK;

RESET search_path;
DROP SCHEMA t4b3 CASCADE;
