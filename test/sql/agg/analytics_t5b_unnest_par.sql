-- Track 5B: LATERAL jsonb_array_elements (SAGG_E_MEMBERS) parallelism (Gather + probed lateral dims + compute threads naggs == 0),
-- SVEC_DICT32 on shredded string member leaves, direct JsonbIterator extraction, and 2048-pair cross-row heap batching.
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=512';
SET max_parallel_workers = 8;
SET max_parallel_workers_per_gather = 4;
SET work_mem = '64MB';
SET jit = off;
SET sift.agg_force = on;

-- 1. Schema mirroring Format 2.0 sift_col (shredded) + sift_table (unshredded) + composite-key probed dim
CREATE TABLE t5b_periods (
  id int4 PRIMARY KEY,
  bucket text NOT NULL
);
CREATE TABLE t5b_entities (
  id int4 PRIMARY KEY,
  tenant_id int4 NOT NULL,
  tier text NOT NULL
);
CREATE TABLE t5b_entity_clusters (
  entity_id int4 NOT NULL,
  cluster_id int4 NOT NULL,
  PRIMARY KEY (cluster_id, entity_id)
);
CREATE TABLE t5b_label_maps (
  tenant_id int4 NOT NULL,
  scope text NOT NULL,
  raw_label text NOT NULL,
  mapped_label text NOT NULL
);
CREATE UNIQUE INDEX t5b_label_maps_lookup_idx
  ON t5b_label_maps (tenant_id, scope, raw_label) INCLUDE (mapped_label);

INSERT INTO t5b_periods
SELECT g, 'p_' || g FROM generate_series(1, 34) g;

INSERT INTO t5b_entities
SELECT g, (g % 5) + 1, 'tier_' || (g % 3) FROM generate_series(1, 200) g;

INSERT INTO t5b_entity_clusters
SELECT g, CASE WHEN g <= 120 THEN 1 ELSE 2 END FROM generate_series(1, 200) g;

INSERT INTO t5b_label_maps
SELECT t, 's_' || s, 'lbl_' || l, 'mapped_' || (l % 40)
FROM generate_series(1, 5) t,
     generate_series(1, 4) s,
     generate_series(1, 1000) l;

CREATE TABLE t5b_facts_col (
  id int4 NOT NULL,
  period_id int4 NOT NULL,
  entity_id int4 NOT NULL,
  meta jsonb NOT NULL,
  items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO t5b_facts_col
SELECT
  g,
  ((g - 1) % 34) + 1,
  ((g - 1) % 200) + 1,
  jsonb_build_object('k', g % 100, 't', g % 7),
  jsonb_build_array(
    jsonb_build_object('scope', 's_' || ((g % 4) + 1), 'raw_label', 'lbl_' || ((g % 100) + 1), 'score', (g % 10)::numeric),
    jsonb_build_object('scope', 's_' || (((g + 1) % 4) + 1), 'raw_label', 'lbl_' || (((g * 7) % 100) + 1), 'score', ((g + 3) % 10)::numeric)
  )
FROM generate_series(1, 10000) g;

CREATE INDEX t5b_facts_col_idx ON t5b_facts_col USING sift_col (id, period_id, entity_id, meta, items)
  WITH (paths = 'meta.* int4, items[]{scope text, raw_label text, score float8}');

CREATE TABLE t5b_facts_tbl (
  id int4 NOT NULL,
  period_id int4 NOT NULL,
  entity_id int4 NOT NULL,
  meta jsonb NOT NULL,
  items jsonb NOT NULL
) USING sift_table;

INSERT INTO t5b_facts_tbl SELECT * FROM t5b_facts_col;

VACUUM (FREEZE, ANALYZE) t5b_periods, t5b_entities, t5b_entity_clusters, t5b_label_maps, t5b_facts_col, t5b_facts_tbl;

CREATE FUNCTION t5b_parity(label text, q text) RETURNS TABLE (name text, diff_rows bigint) LANGUAGE plpgsql AS $$
BEGIN
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE 'CREATE TEMP TABLE _t5b_pg AS ' || q;
  PERFORM set_config('sift.enable_agg', 'on', true);
  EXECUTE 'CREATE TEMP TABLE _t5b_sift AS ' || q;
  SELECT count(*) INTO diff_rows FROM (
    (TABLE _t5b_pg EXCEPT ALL TABLE _t5b_sift)
    UNION ALL
    (TABLE _t5b_sift EXCEPT ALL TABLE _t5b_pg)
  ) d;
  DROP TABLE _t5b_pg, _t5b_sift;
  name := label;
  RETURN NEXT;
END $$;

CREATE FUNCTION t5b_err(q text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  EXECUTE q;
  RETURN 'ok';
EXCEPTION WHEN OTHERS THEN
  RETURN SQLSTATE || ': ' || SQLERRM;
END $$;

-- 2. Section 0 (2-arm UNION ALL) + Case 2A + Case 2B + Case 3A across shredded sift_col and unshredded sift_table
SELECT * FROM t5b_parity('section0_col', $q$
  WITH arm1 AS (
    SELECT f.id, f.period_id, (f.meta->>'k')::int4 AS mk, en.tenant_id,
           e->>'scope' AS scope, e->>'raw_label' AS raw_label,
           COALESCE(lm.mapped_label, e->>'raw_label') AS final_label,
           count(*) AS cnt, sum((e->>'score')::float8) AS tot
    FROM t5b_facts_col f
    JOIN t5b_periods p ON p.id = f.period_id
    JOIN t5b_entities en ON en.id = f.entity_id
    JOIN t5b_entity_clusters ec ON ec.entity_id = en.id AND ec.cluster_id = 1
    CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
    LEFT JOIN LATERAL (
      SELECT m.mapped_label
      FROM t5b_label_maps m
      WHERE m.tenant_id = en.tenant_id
        AND m.scope = e->>'scope'
        AND m.raw_label = e->>'raw_label'
      LIMIT 1
    ) lm ON true
    WHERE f.period_id BETWEEN 1 AND 20
    GROUP BY 1, 2, 3, 4, 5, 6, 7
  ),
  arm2 AS (
    SELECT f.id, f.period_id, (f.meta->>'k')::int4 AS mk, en.tenant_id,
           e->>'scope' AS scope, e->>'raw_label' AS raw_label,
           COALESCE(lm.mapped_label, e->>'raw_label') AS final_label,
           count(*) AS cnt, avg((e->>'score')::float8) AS avg_score
    FROM t5b_facts_col f
    JOIN t5b_periods p ON p.id = f.period_id
    JOIN t5b_entities en ON en.id = f.entity_id
    JOIN t5b_entity_clusters ec ON ec.entity_id = en.id AND ec.cluster_id = 1
    CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
    LEFT JOIN LATERAL (
      SELECT m.mapped_label
      FROM t5b_label_maps m
      WHERE m.tenant_id = en.tenant_id
        AND m.scope = e->>'scope'
        AND m.raw_label = e->>'raw_label'
      LIMIT 1
    ) lm ON true
    WHERE f.period_id BETWEEN 1 AND 20
    GROUP BY 1, 2, 3, 4, 5, 6, 7
  )
  SELECT 'arm1' AS arm, id, period_id, mk, tenant_id, scope, raw_label, final_label, cnt, round(tot::numeric, 6) AS metric FROM arm1
  UNION ALL
  SELECT 'arm2' AS arm, id, period_id, mk, tenant_id, scope, raw_label, final_label, cnt, round(avg_score::numeric, 6) AS metric FROM arm2
$q$);

SELECT * FROM t5b_parity('section0_tbl', $q$
  SELECT f.id, f.period_id, (f.meta->>'k')::int4 AS mk, en.tenant_id,
         e->>'scope' AS scope, e->>'raw_label' AS raw_label,
         COALESCE(lm.mapped_label, e->>'raw_label') AS final_label,
         count(*) AS cnt, round(sum((e->>'score')::float8)::numeric, 6) AS metric
  FROM t5b_facts_tbl f
  JOIN t5b_periods p ON p.id = f.period_id
  JOIN t5b_entities en ON en.id = f.entity_id
  JOIN t5b_entity_clusters ec ON ec.entity_id = en.id AND ec.cluster_id = 1
  CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
  LEFT JOIN LATERAL (
    SELECT m.mapped_label
    FROM t5b_label_maps m
    WHERE m.tenant_id = en.tenant_id
      AND m.scope = e->>'scope'
      AND m.raw_label = e->>'raw_label'
    LIMIT 1
  ) lm ON true
  WHERE f.period_id BETWEEN 1 AND 20
  GROUP BY 1, 2, 3, 4, 5, 6, 7
$q$);

-- Case 2A: Outer Sift Aggregate with probed lateral dim must use Gather (Workers Planned >= 2, Parallel Aware)
SET parallel_setup_cost = 10;
SET random_page_cost = 1.1;

SELECT * FROM t5b_parity('case2a_members_probed', $q$
  SELECT f.id, f.period_id, e->>'scope' AS scope, e->>'raw_label' AS raw_label,
         COALESCE(lm.mapped_label, e->>'raw_label') AS final_label, count(*)
  FROM t5b_facts_col f
  JOIN t5b_entities en ON en.id = f.entity_id
  CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
  LEFT JOIN LATERAL (
    SELECT m.mapped_label FROM t5b_label_maps m
    WHERE m.tenant_id = en.tenant_id AND m.scope = 's_1'
    LIMIT 1
  ) lm ON true
  WHERE f.period_id BETWEEN 1 AND 3
  GROUP BY 1, 2, 3, 4, 5
$q$);

SELECT * FROM t5b_parity('case2a_recordset_probed', $q$
  SELECT f.id, f.period_id, e.scope, e.raw_label,
         COALESCE(lm.mapped_label, e.raw_label) AS final_label, count(*)
  FROM t5b_facts_col f
  JOIN t5b_entities en ON en.id = f.entity_id
  CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS e(scope text, raw_label text, score float8)
  LEFT JOIN LATERAL (
    SELECT m.mapped_label FROM t5b_label_maps m
    WHERE m.tenant_id = en.tenant_id AND m.scope = e.scope AND m.raw_label = e.raw_label
    LIMIT 1
  ) lm ON true
  WHERE f.period_id BETWEEN 1 AND 3
  GROUP BY 1, 2, 3, 4, 5
$q$);

DO $$
DECLARE
  plan_json jsonb;
  sift_nodes int;
  gather_workers int;
  par_nodes int;
  direct_probes bigint;
  first_row_tbls int;
BEGIN
  EXECUTE $q$
    EXPLAIN (ANALYZE, VERBOSE, FORMAT JSON)
    SELECT f.id, f.period_id, e->>'scope', e->>'raw_label',
           COALESCE(lm.mapped_label, e->>'raw_label'), count(*)
    FROM t5b_facts_col f
    JOIN t5b_entities en ON en.id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
    LEFT JOIN LATERAL (
      SELECT m.mapped_label FROM t5b_label_maps m
      WHERE m.tenant_id = en.tenant_id AND m.scope = 's_1'
      LIMIT 1
    ) lm ON true
    WHERE f.period_id BETWEEN 1 AND 3
    GROUP BY 1, 2, 3, 4, 5
  $q$ INTO plan_json;
  SELECT count(*) INTO sift_nodes
  FROM jsonb_path_query(plan_json, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
  SELECT coalesce(max((v)::int), 0) INTO gather_workers
  FROM jsonb_path_query(plan_json, '$.** ? (@."Node Type" == "Gather")."Workers Planned"') v;
  SELECT count(*) INTO par_nodes
  FROM jsonb_path_query(plan_json, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Parallel Aware" == true)');
  SELECT coalesce(sum((v)::bigint), 0) INTO direct_probes
  FROM jsonb_path_query(plan_json, '$.**."Child Direct Probes"') v;
  SELECT coalesce(max((v)::int), 0) INTO first_row_tbls
  FROM jsonb_path_query(plan_json, '$.**."First Row Lookup Tables"') v;
  IF sift_nodes < 2 OR gather_workers < 2 OR par_nodes < 1 OR direct_probes < 1 OR first_row_tbls <> 0 THEN
    RAISE EXCEPTION 'Case 2A plan regression: sift_nodes=%, gather_workers=%, par_nodes=%, probes=%, first_row=%',
      sift_nodes, gather_workers, par_nodes, direct_probes, first_row_tbls;
  END IF;
END $$;

RESET parallel_setup_cost;
RESET random_page_cost;

-- Case 2B: Pure SELECT DISTINCT (naggs == 0) over jsonb_array_elements -> multi-threaded Sift Aggregate
SELECT * FROM t5b_parity('case2b_col', $q$
  SELECT DISTINCT en.tenant_id, e->>'scope' AS scope, e->>'raw_label' AS raw_label
  FROM t5b_facts_col f
  JOIN t5b_entities en ON en.id = f.entity_id
  CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
  WHERE f.period_id BETWEEN 1 AND 20
$q$);

-- SVEC_DICT32 group-by, FILTER, MIN/MAX, STRING_AGG & count(distinct) paths on shredded SAGG_E_MEMBERS
SELECT * FROM t5b_parity('dict32_single_key_col', $q$
  SELECT e->>'scope' AS scope, count(*) AS cnt,
         count(*) FILTER (WHERE e->>'raw_label' = 'lbl_1') AS fcnt,
         min(e->>'raw_label') AS mn, max(e->>'raw_label') AS mx,
         count(DISTINCT e->>'raw_label') AS d
  FROM t5b_facts_col f
  CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
  WHERE f.period_id BETWEEN 1 AND 20
  GROUP BY 1
$q$);

SELECT * FROM t5b_parity('dict32_filter_ext_col', $q$
  SELECT count(*) FILTER (WHERE e->>'scope' IN ('s_1', 's_2')) AS fcnt,
         min(e->>'scope') FILTER (WHERE e->>'scope' LIKE 's_%') AS mn,
         max(e->>'raw_label') AS mx
  FROM t5b_facts_col f
  CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
  WHERE f.period_id BETWEEN 1 AND 5
$q$);

DO $$
DECLARE
  plan_json jsonb;
  sift_nodes int;
  reread_rows bigint;
BEGIN
  EXECUTE $q$
    EXPLAIN (ANALYZE, VERBOSE, FORMAT JSON)
    SELECT DISTINCT en.tenant_id, e->>'scope', e->>'raw_label'
    FROM t5b_facts_col f
    JOIN t5b_entities en ON en.id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
    WHERE f.period_id BETWEEN 1 AND 20
  $q$ INTO plan_json;
  SELECT count(*) INTO sift_nodes
  FROM jsonb_path_query(plan_json, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
  IF sift_nodes < 1 THEN
    RAISE EXCEPTION 'Case 2B expected Sift Aggregate, got %', sift_nodes;
  END IF;

  -- Case 3A: Unshredded sift_table direct JsonbIterator + 2048-pair cross-row batching
  EXECUTE $q$
    EXPLAIN (ANALYZE, VERBOSE, FORMAT JSON)
    SELECT f.entity_id, e->>'scope', e->>'raw_label', count(*)
    FROM t5b_facts_tbl f
    CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
    WHERE f.period_id BETWEEN 1 AND 20
    GROUP BY f.entity_id, e->>'scope', e->>'raw_label'
  $q$ INTO plan_json;
  SELECT count(*) INTO sift_nodes
  FROM jsonb_path_query(plan_json, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
  SELECT coalesce(max((v)::bigint), 0) INTO reread_rows
  FROM jsonb_path_query(plan_json, '$.**."Rows Reread From Heap"') v;
  IF sift_nodes < 1 OR reread_rows < 1000 THEN
    RAISE EXCEPTION 'Case 3A expected Sift Aggregate with heap rereads, got nodes=%, reread=%', sift_nodes, reread_rows;
  END IF;
END $$;

SELECT * FROM t5b_parity('case3a_tbl', $q$
  SELECT f.entity_id, e->>'scope' AS scope, e->>'raw_label' AS raw_label, count(*)
  FROM t5b_facts_tbl f
  CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
  WHERE f.period_id BETWEEN 1 AND 20
  GROUP BY f.entity_id, e->>'scope', e->>'raw_label'
$q$);

-- 3. Edge cases: empty array, NULL/non-object elements, missing/null fields, non-string fields, long strings, WITH ORDINALITY, LEFT JOIN, scalar 22023, object 22023, ReScan
CREATE TABLE t5b_edge_tbl (id int4, k int4, items jsonb) USING sift_table;
INSERT INTO t5b_edge_tbl VALUES
  (1, 1, '[]'::jsonb),
  (2, 1, '[null, {"scope": "s_long_string_over_12_bytes", "raw_label": 12345, "score": 2.5}, 42, "txt", true, [1, 2]]'::jsonb),
  (3, 2, '[{"scope": null, "raw_label": {"nested": [1, true]}, "score": "bad_num"}, {"raw_label": false}]'::jsonb),
  (4, 2, '[{"scope": "ok", "raw_label": "v", "score": 7}]'::jsonb);
INSERT INTO t5b_edge_tbl
SELECT g, g % 3,
  CASE WHEN g % 5 = 0 THEN '[]'::jsonb
       ELSE jsonb_build_array(jsonb_build_object('scope', 's_' || (g % 4), 'raw_label', 'long_label_value_' || (g % 20), 'score', g % 9))
  END
FROM generate_series(10, 2200) g;

CREATE TABLE t5b_edge_col (LIKE t5b_edge_tbl) WITH (autovacuum_enabled = false);
INSERT INTO t5b_edge_col SELECT * FROM t5b_edge_tbl;
CREATE INDEX t5b_edge_col_idx ON t5b_edge_col USING sift_col (id, k, items)
  WITH (paths = 'items[]{scope text, raw_label text, score float8}');
VACUUM (FREEZE, ANALYZE) t5b_edge_tbl, t5b_edge_col;

SELECT * FROM t5b_parity('edge_tbl_left_ord_first', $q$
  SELECT f.k, e.ordinality, e.value->>'scope' AS sc, e.value->>'raw_label' AS lbl, count(*)
  FROM t5b_edge_tbl f
  LEFT JOIN LATERAL jsonb_array_elements(f.items) WITH ORDINALITY AS e(value, ordinality) ON true
  GROUP BY 1, 2, 3, 4
$q$);

SELECT * FROM t5b_parity('edge_tbl_left_ord_mid', $q$
  SELECT f.k, e.value->>'scope' AS sc, e.ordinality, e.value->>'raw_label' AS lbl, count(*)
  FROM t5b_edge_tbl f
  LEFT JOIN LATERAL jsonb_array_elements(f.items) WITH ORDINALITY AS e(value, ordinality) ON true
  GROUP BY 1, 2, 3, 4
$q$);

SELECT * FROM t5b_parity('edge_col_left_ord_first', $q$
  SELECT f.k, e.ordinality, e.value->>'scope' AS sc, e.value->>'raw_label' AS lbl, count(*)
  FROM t5b_edge_col f
  LEFT JOIN LATERAL jsonb_array_elements(f.items) WITH ORDINALITY AS e(value, ordinality) ON true
  GROUP BY 1, 2, 3, 4
$q$);

-- Multi-row & single-large-row crossing SIFT_VEC_LEN (2048) pairs in batching
CREATE TABLE t5b_big_batch (id int4, items jsonb) USING sift_table;
INSERT INTO t5b_big_batch
SELECT g,
  (SELECT jsonb_agg(jsonb_build_object('scope', 'b_' || (i % 5), 'raw_label', 'big_lbl_' || (i % 50)))
   FROM generate_series(1, 1500) i)
FROM generate_series(1, 3) g;
VACUUM (FREEZE, ANALYZE) t5b_big_batch;

SELECT * FROM t5b_parity('big_batch_2048_boundary', $q$
  SELECT e->>'scope' AS sc, e->>'raw_label' AS lbl, count(*)
  FROM t5b_big_batch f
  CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
  GROUP BY 1, 2
$q$);

SELECT * FROM t5b_parity('edge_tbl_valid_cast', $q$
  SELECT f.k, e->>'scope' AS sc, sum((e->>'score')::float8) AS s
  FROM t5b_edge_tbl f
  CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
  WHERE f.id <> 3
  GROUP BY 1, 2
$q$);

SELECT * FROM t5b_parity('edge_col_valid_cast', $q$
  SELECT f.k, e->>'scope' AS sc, sum((e->>'score')::float8) AS s
  FROM t5b_edge_col f
  CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
  WHERE f.id <> 3
  GROUP BY 1, 2
$q$);

-- Late cast error parity (id = 3 has score = 'bad_num')
SELECT t5b_err('SELECT e->>''scope'', sum((e->>''score'')::float8) FROM t5b_edge_tbl f, jsonb_array_elements(f.items) e GROUP BY 1') AS tbl_cast_err;
SELECT t5b_err('SELECT e->>''scope'', sum((e->>''score'')::float8) FROM t5b_edge_col f, jsonb_array_elements(f.items) e GROUP BY 1') AS col_cast_err;

-- Scalar & object JSONB 22023 error semantics
INSERT INTO t5b_edge_tbl VALUES (9999, 1, '42'::jsonb);
INSERT INTO t5b_edge_col VALUES (9999, 1, '42'::jsonb);
SELECT t5b_err('SELECT e->>''scope'', count(*) FROM t5b_edge_tbl f, jsonb_array_elements(f.items) e GROUP BY 1') AS tbl_scalar_err;
SELECT t5b_err('SELECT e->>''scope'', count(*) FROM t5b_edge_col f, jsonb_array_elements(f.items) e GROUP BY 1') AS col_scalar_err;

UPDATE t5b_edge_tbl SET items = '{"a": 1}'::jsonb WHERE id = 9999;
UPDATE t5b_edge_col SET items = '{"a": 1}'::jsonb WHERE id = 9999;
SELECT t5b_err('SELECT e->>''scope'', count(*) FROM t5b_edge_tbl f, jsonb_array_elements(f.items) e GROUP BY 1') AS tbl_obj_err;
SELECT t5b_err('SELECT e->>''scope'', count(*) FROM t5b_edge_col f, jsonb_array_elements(f.items) e GROUP BY 1') AS col_obj_err;

-- ReScan test via correlated lateral / prepared statement
PREPARE t5b_rescan_q (int4) AS
  SELECT e->>'scope' AS sc, count(*) AS cnt
  FROM t5b_facts_tbl f
  CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
  WHERE f.period_id = $1
  GROUP BY 1
  ORDER BY 1;
EXECUTE t5b_rescan_q(1);
EXECUTE t5b_rescan_q(2);
DEALLOCATE t5b_rescan_q;

SELECT * FROM t5b_parity('rescan_subplan', $q$
  SELECT p.id, (
    SELECT count(DISTINCT e->>'raw_label')
    FROM t5b_facts_tbl f
    CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
    WHERE f.period_id = p.id
  )
  FROM t5b_periods p
  WHERE p.id <= 4
$q$);

DROP FUNCTION t5b_parity(text, text), t5b_err(text);
DROP TABLE t5b_periods, t5b_entities, t5b_entity_clusters, t5b_label_maps, t5b_facts_col, t5b_facts_tbl, t5b_edge_tbl, t5b_edge_col, t5b_big_batch;
