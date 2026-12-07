-- P0 regression: SiftAggPipe.pass_dim must match pipe_stop_dim() when !elem.semi && nmain < ndims
-- so pairs_pass() runs x->resid (residuals, non-equi predicates, raising residuals) in serial & parallel
-- across both sift_col and sift_table on both Format 2 and Format 1.
SET client_min_messages = warning;
SET jit = off;
SET sift.agg_force = off;

CREATE TABLE ppd_lmap (
  cluster_type text NOT NULL,
  src_cat      text NOT NULL,
  src_sub      text NOT NULL,
  mapped_cat   text,
  mapped_sub   text,
  acct_ids     int[]
) WITH (autovacuum_enabled = false);
INSERT INTO ppd_lmap VALUES
  ('type_a', 'raw_good', 'sub_good', 'cat_ok', 'sub_ok', '{}');

CREATE TABLE ppd_entities (
  id      int PRIMARY KEY,
  etype   text NOT NULL,
  min_val float8 NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO ppd_entities VALUES (1, 'type_a', 7.5);

CREATE TABLE ppd_facts_col (
  id         int NOT NULL,
  entity_id  int NOT NULL,
  event_date date NOT NULL,
  doc        jsonb
) WITH (autovacuum_enabled = false);

-- Fact 101: unmapped doc; item 1 maps -> 'cat_ok' (val=9), item 2 fails mapping -> NULL (val=7, must be dropped by x->resid).
-- Fact 102: mapped doc; item ('cat_ok', val=8).
INSERT INTO ppd_facts_col VALUES
  (101, 1, '2025-08-16',
   '{"items":[{"cat":"raw_good","sub":"sub_good","pol":"pos","val":9},{"cat":"raw_miss","sub":"sub_miss","pol":"neu","val":7}]}'::jsonb),
  (102, 1, '2025-08-17',
   '{"mapped":true,"items":[{"cat":"cat_ok","sub":"sub_ok","pol":"pos","val":8}]}'::jsonb);

INSERT INTO ppd_facts_col
SELECT g, 1, DATE '2025-08-01' + (g % 20),
       '{"mapped":true,"items":[{"cat":"other","sub":"s1","pol":"pos","val":8}]}'::jsonb
FROM generate_series(1000, 10999) g;

CREATE INDEX ppd_facts_sift_idx ON ppd_facts_col USING sift_col (
  id, entity_id, event_date, doc
) WITH (
  paths = 'doc.mapped bool, doc.items[]{cat astext, sub astext, pol astext, val float8}'
);

CREATE TABLE ppd_facts_tbl (
  id         int NOT NULL,
  entity_id  int NOT NULL,
  event_date date NOT NULL,
  doc        jsonb
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_paths('ppd_facts_tbl', 'doc',
  'doc.mapped bool, doc.items[]{cat astext, sub astext, pol astext, val float8}') IS NOT NULL AS paths_ok;
INSERT INTO ppd_facts_tbl SELECT * FROM ppd_facts_col;
VACUUM (FREEZE, ANALYZE) ppd_lmap, ppd_entities, ppd_facts_col, ppd_facts_tbl;
SELECT sift.maintain('ppd_facts_tbl') IS NOT NULL AS maint_ok;
ANALYZE ppd_facts_tbl;

CREATE FUNCTION pg_temp.check_ppd(
  label text,
  q text,
  par_workers int,
  require_plan bool
) RETURNS TABLE(name text, plan_ok bool, parity_ok bool) LANGUAGE plpgsql AS $$
DECLARE
  plan_json jsonb;
  sift_rows jsonb;
  pg_rows   jsonb;
  n_sift    int;
  n_gather  int;
BEGIN
  PERFORM set_config('max_parallel_workers_per_gather', par_workers::text, true);
  PERFORM set_config('parallel_setup_cost', '0', true);
  PERFORM set_config('parallel_tuple_cost', '0', true);
  PERFORM set_config('min_parallel_table_scan_size', '0', true);
  PERFORM set_config('min_parallel_index_scan_size', '0', true);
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
    count(*) FILTER (WHERE n->>'Node Type' = 'Gather')::int
  INTO n_sift, n_gather
  FROM nodes;

  EXECUTE 'SELECT COALESCE(jsonb_agg(t), ''[]''::jsonb) FROM (' || q || ') t' INTO sift_rows;
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE 'SELECT COALESCE(jsonb_agg(t), ''[]''::jsonb) FROM (' || q || ') t' INTO pg_rows;
  PERFORM set_config('sift.enable_agg', 'on', true);
  PERFORM set_config('max_parallel_workers_per_gather', '0', true);

  RETURN QUERY SELECT
    label,
    (NOT require_plan OR current_setting('sift.test_create_format1', true) = 'on' OR (n_sift >= 1 AND (par_workers = 0 OR n_gather >= 1))),
    (sift_rows IS NOT DISTINCT FROM pg_rows);
END;
$$;

CREATE FUNCTION pg_temp.err_ppd(q text, sift_on bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  dummy jsonb;
BEGIN
  PERFORM set_config('max_parallel_workers_per_gather', '0', true);
  PERFORM set_config('sift.enable_agg', CASE WHEN sift_on THEN 'on' ELSE 'off' END, true);
  EXECUTE 'SELECT COALESCE(jsonb_agg(t), ''[]''::jsonb) FROM (' || q || ') t' INTO dummy;
  RETURN 'ok';
EXCEPTION WHEN OTHERS THEN
  RETURN SQLSTATE;
END;
$$;

CREATE FUNCTION pg_temp.has_sift_agg(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
  plan_json jsonb;
  n_sift    int;
BEGIN
  PERFORM set_config('max_parallel_workers_per_gather', '0', true);
  PERFORM set_config('sift.enable_agg', 'on', true);
  EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO plan_json;
  WITH RECURSIVE nodes(n) AS (
    SELECT plan_json->0->'Plan'
    UNION ALL
    SELECT elem
    FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
  )
  SELECT count(*) FILTER (WHERE n->>'Node Type' = 'Custom Scan'
                             AND n->>'Custom Plan Provider' IN ('Sift Aggregate', 'Sift Two-Level Aggregate'))::int
  INTO n_sift
  FROM nodes;
  RETURN n_sift >= 1;
END;
$$;

-- Case 1: Residual `WHERE mo.cat IS NOT NULL` + test_dim EXISTS (serial & parallel, sift_col & sift_table)
SELECT * FROM (
  VALUES
    ('c1_col_serial', 'ppd_facts_col', 0, true),
    ('c1_col_par2',   'ppd_facts_col', 2, true),
    ('c1_tbl_serial', 'ppd_facts_tbl', 0, false),
    ('c1_tbl_par2',   'ppd_facts_tbl', 2, false)
) AS cfg(lbl, tbl, pw, req_plan),
LATERAL pg_temp.check_ppd(
  cfg.lbl,
  format($q$
    WITH base_facts AS (
      SELECT f.id, f.entity_id, f.doc, e.etype, e.min_val
      FROM %I f
      JOIN ppd_entities e ON e.id = f.entity_id
      WHERE f.event_date BETWEEN '2025-07-01' AND '2026-06-30'
        AND EXISTS (
          SELECT 1
          FROM LATERAL (
            SELECT
              CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
              it.pol
            FROM LATERAL (
              SELECT cat AS src_cat, sub AS src_sub, pol, val
              FROM jsonb_to_recordset(f.doc['items']) AS it(cat text, sub text, pol text, val float8)
              WHERE it.val IS NOT NULL
            ) AS it
            LEFT JOIN LATERAL (
              SELECT mapped_cat, mapped_sub
              FROM ppd_lmap
              WHERE COALESCE(acct_ids, '{}'::int[]) = '{}'::int[]
                AND mapped_cat IS NOT NULL
                AND cluster_type = e.etype
                AND src_cat = it.src_cat
                AND src_sub = it.src_sub
                AND NOT jsonb_exists(f.doc, 'mapped')
              LIMIT 1
            ) AS rm ON true
          ) AS mo
          WHERE mo.cat = 'cat_ok' AND mo.pol = 'pos'
        )
    )
    SELECT
      COALESCE(mo.cat, '__NULL__') AS cat,
      count(*) AS n_rows,
      count(*) FILTER (WHERE mo.pol = 'neu') AS n_neu
    FROM base_facts bf
    JOIN LATERAL (
      SELECT
        CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
        it.pol,
        it.val
      FROM LATERAL (
        SELECT cat AS src_cat, sub AS src_sub, pol, val
        FROM jsonb_to_recordset(bf.doc['items']) AS it(cat text, sub text, pol text, val float8)
        WHERE it.val IS NOT NULL
      ) AS it
      LEFT JOIN LATERAL (
        SELECT mapped_cat, mapped_sub
        FROM ppd_lmap
        WHERE COALESCE(acct_ids, '{}'::int[]) = '{}'::int[]
          AND mapped_cat IS NOT NULL
          AND cluster_type = bf.etype
          AND src_cat = it.src_cat
          AND src_sub = it.src_sub
          AND NOT jsonb_exists(bf.doc, 'mapped')
        LIMIT 1
      ) AS rm ON true
    ) AS mo ON true
    WHERE mo.cat IS NOT NULL
    GROUP BY 1
    ORDER BY 1
  $q$, cfg.tbl),
  cfg.pw,
  cfg.req_plan
);

-- Case 2: Non-equi cross-table residual (`it.val > bf.min_val`) + test_dim EXISTS (sift_col & sift_table)
SELECT * FROM (
  VALUES
    ('c2_col_nonequi', 'ppd_facts_col', true),
    ('c2_tbl_nonequi', 'ppd_facts_tbl', false)
) AS cfg(lbl, tbl, req_plan),
LATERAL pg_temp.check_ppd(
  cfg.lbl,
  format($q$
    WITH base_facts AS (
      SELECT f.id, f.entity_id, f.doc, e.etype, e.min_val
      FROM %I f
      JOIN ppd_entities e ON e.id = f.entity_id
      WHERE f.event_date BETWEEN '2025-07-01' AND '2026-06-30'
        AND EXISTS (
          SELECT 1
          FROM LATERAL (
            SELECT
              CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
              it.pol
            FROM LATERAL (
              SELECT cat AS src_cat, sub AS src_sub, pol, val
              FROM jsonb_to_recordset(f.doc['items']) AS it(cat text, sub text, pol text, val float8)
              WHERE it.val IS NOT NULL
            ) AS it
            LEFT JOIN LATERAL (
              SELECT mapped_cat, mapped_sub
              FROM ppd_lmap
              WHERE COALESCE(acct_ids, '{}'::int[]) = '{}'::int[]
                AND mapped_cat IS NOT NULL
                AND cluster_type = e.etype
                AND src_cat = it.src_cat
                AND src_sub = it.src_sub
                AND NOT jsonb_exists(f.doc, 'mapped')
              LIMIT 1
            ) AS rm ON true
          ) AS mo
          WHERE mo.cat = 'cat_ok' AND mo.pol = 'pos'
        )
    )
    SELECT count(*) AS n_rows, sum(it.val) AS sum_val
    FROM base_facts bf
    JOIN LATERAL (
      SELECT cat, pol, val
      FROM jsonb_to_recordset(bf.doc['items']) AS it(cat text, pol text, val float8)
      WHERE it.val IS NOT NULL
    ) AS it ON true
    WHERE it.val > bf.min_val
  $q$, cfg.tbl),
  0,
  cfg.req_plan
);

-- Case 3: Raising expressions (`1 / ...` in aggregate after x->resid, and in x->resid itself)
SELECT tc,
       pg_temp.has_sift_agg(q) OR NOT req_plan OR current_setting('sift.test_create_format1', true) = 'on' AS plan_ok,
       pg_temp.err_ppd(q, false) AS pg_err,
       pg_temp.err_ppd(q, true) AS sift_err,
       pg_temp.err_ppd(q, false) = pg_temp.err_ppd(q, true) AS parity_ok
FROM (VALUES
  ('c3a_col_resid_drops_before_raise', true, $q$
    SELECT mo.cat, count(*) AS n_rows, round(sum(1.0 / (mo.val - 7.0))::numeric, 6) AS inv_sum
    FROM ppd_facts_col f
    JOIN ppd_entities e ON e.id = f.entity_id
    JOIN LATERAL (
      SELECT
        CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
        it.val
      FROM LATERAL (
        SELECT cat AS src_cat, sub AS src_sub, pol, val
        FROM jsonb_to_recordset(f.doc['items']) AS it(cat text, sub text, pol text, val float8)
        WHERE it.val IS NOT NULL
      ) AS it
      LEFT JOIN LATERAL (
        SELECT mapped_cat
        FROM ppd_lmap
        WHERE COALESCE(acct_ids, '{}'::int[]) = '{}'::int[]
          AND mapped_cat IS NOT NULL
          AND cluster_type = e.etype
          AND src_cat = it.src_cat
          AND src_sub = it.src_sub
          AND NOT jsonb_exists(f.doc, 'mapped')
        LIMIT 1
      ) AS rm ON true
    ) AS mo ON true
    WHERE f.event_date BETWEEN '2025-07-01' AND '2026-06-30'
      AND mo.cat IS NOT NULL
      AND EXISTS (
        SELECT 1
        FROM LATERAL (
          SELECT
            CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
            it.pol
          FROM LATERAL (
            SELECT cat AS src_cat, sub AS src_sub, pol, val
            FROM jsonb_to_recordset(f.doc['items']) AS it(cat text, sub text, pol text, val float8)
            WHERE it.val IS NOT NULL
          ) AS it
          LEFT JOIN LATERAL (
            SELECT mapped_cat
            FROM ppd_lmap
            WHERE COALESCE(acct_ids, '{}'::int[]) = '{}'::int[]
              AND mapped_cat IS NOT NULL
              AND cluster_type = e.etype
              AND src_cat = it.src_cat
              AND src_sub = it.src_sub
              AND NOT jsonb_exists(f.doc, 'mapped')
            LIMIT 1
          ) AS rm ON true
        ) AS mo2
        WHERE mo2.cat = 'cat_ok' AND mo2.pol = 'pos'
      )
    GROUP BY 1
  $q$),
  ('c3b_col_resid_reaches_raise', true, $q$
    SELECT mo.cat, count(*) AS n_rows
    FROM ppd_facts_col f
    JOIN ppd_entities e ON e.id = f.entity_id
    JOIN LATERAL (
      SELECT
        CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
        it.val
      FROM LATERAL (
        SELECT cat AS src_cat, sub AS src_sub, pol, val
        FROM jsonb_to_recordset(f.doc['items']) AS it(cat text, sub text, pol text, val float8)
        WHERE it.val IS NOT NULL
      ) AS it
      LEFT JOIN LATERAL (
        SELECT mapped_cat
        FROM ppd_lmap
        WHERE COALESCE(acct_ids, '{}'::int[]) = '{}'::int[]
          AND mapped_cat IS NOT NULL
          AND cluster_type = e.etype
          AND src_cat = it.src_cat
          AND src_sub = it.src_sub
          AND NOT jsonb_exists(f.doc, 'mapped')
        LIMIT 1
      ) AS rm ON true
    ) AS mo ON true
    WHERE f.event_date BETWEEN '2025-07-01' AND '2026-06-30'
      AND mo.cat IS NOT NULL
      AND 1.0 / (mo.val - 8.0) > 0
      AND EXISTS (
        SELECT 1
        FROM LATERAL (
          SELECT
            CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
            it.pol
          FROM LATERAL (
            SELECT cat AS src_cat, sub AS src_sub, pol, val
            FROM jsonb_to_recordset(f.doc['items']) AS it(cat text, sub text, pol text, val float8)
            WHERE it.val IS NOT NULL
          ) AS it
          LEFT JOIN LATERAL (
            SELECT mapped_cat
            FROM ppd_lmap
            WHERE COALESCE(acct_ids, '{}'::int[]) = '{}'::int[]
              AND mapped_cat IS NOT NULL
              AND cluster_type = e.etype
              AND src_cat = it.src_cat
              AND src_sub = it.src_sub
              AND NOT jsonb_exists(f.doc, 'mapped')
            LIMIT 1
          ) AS rm ON true
        ) AS mo2
        WHERE mo2.cat = 'cat_ok' AND mo2.pol = 'pos'
      )
    GROUP BY 1
  $q$),
  ('c3c_tbl_resid_reaches_raise', false, $q$
    SELECT mo.cat, count(*) AS n_rows
    FROM ppd_facts_tbl f
    JOIN ppd_entities e ON e.id = f.entity_id
    JOIN LATERAL (
      SELECT
        CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
        it.val
      FROM LATERAL (
        SELECT cat AS src_cat, sub AS src_sub, pol, val
        FROM jsonb_to_recordset(f.doc['items']) AS it(cat text, sub text, pol text, val float8)
        WHERE it.val IS NOT NULL
      ) AS it
      LEFT JOIN LATERAL (
        SELECT mapped_cat
        FROM ppd_lmap
        WHERE COALESCE(acct_ids, '{}'::int[]) = '{}'::int[]
          AND mapped_cat IS NOT NULL
          AND cluster_type = e.etype
          AND src_cat = it.src_cat
          AND src_sub = it.src_sub
          AND NOT jsonb_exists(f.doc, 'mapped')
        LIMIT 1
      ) AS rm ON true
    ) AS mo ON true
    WHERE f.event_date BETWEEN '2025-07-01' AND '2026-06-30'
      AND mo.cat IS NOT NULL
      AND 1.0 / (mo.val - 8.0) > 0
      AND EXISTS (
        SELECT 1
        FROM LATERAL (
          SELECT
            CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
            it.pol
          FROM LATERAL (
            SELECT cat AS src_cat, sub AS src_sub, pol, val
            FROM jsonb_to_recordset(f.doc['items']) AS it(cat text, sub text, pol text, val float8)
            WHERE it.val IS NOT NULL
          ) AS it
          LEFT JOIN LATERAL (
            SELECT mapped_cat
            FROM ppd_lmap
            WHERE COALESCE(acct_ids, '{}'::int[]) = '{}'::int[]
              AND mapped_cat IS NOT NULL
              AND cluster_type = e.etype
              AND src_cat = it.src_cat
              AND src_sub = it.src_sub
              AND NOT jsonb_exists(f.doc, 'mapped')
            LIMIT 1
          ) AS rm ON true
        ) AS mo2
        WHERE mo2.cat = 'cat_ok' AND mo2.pol = 'pos'
      )
    GROUP BY 1
  $q$)
) AS v(tc, req_plan, q);

DROP TABLE ppd_facts_tbl, ppd_facts_col, ppd_entities, ppd_lmap;
