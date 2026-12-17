-- Analytics Track 4D-1a + Track 4D-2 + Track 4C-2 Neon Bug #3:
-- provably non-empty VALUES dim in join_empty_reads(), uncorrelated non-volatile
-- subqueries for SAGG_EMPTY_FIRST, exact pathkey dominance in sorted_beaten(),
-- and sound cut_param_rels_match() + RANGE dim guard on star_filter_covers_cut().
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
BEGIN;
SET LOCAL client_min_messages = warning;
SET LOCAL jit = off;
SET LOCAL sift.agg_force = off;
CREATE SCHEMA sift_4d_repro;
SET LOCAL search_path = sift_4d_repro, public;

CREATE TABLE entities (
  id int PRIMARY KEY,
  kind text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE entity_clusters (
  id int PRIMARY KEY,
  cluster_id int NOT NULL,
  entity_id int NOT NULL,
  removed_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE INDEX entity_clusters_cid_eid_idx
  ON entity_clusters (cluster_id, entity_id) WHERE removed_at IS NULL;

CREATE TABLE label_maps (
  id int PRIMARY KEY,
  kind text NOT NULL,
  src_cat text NOT NULL,
  src_sub text NOT NULL,
  out_cat text,
  out_sub text,
  scope_ids int[]
) WITH (autovacuum_enabled = false);
CREATE INDEX label_maps_lookup_idx
  ON label_maps (kind, src_cat, src_sub) WHERE out_cat IS NOT NULL;

CREATE TABLE facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  removed_at timestamptz,
  doc jsonb NOT NULL,
  notes jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO entities
SELECT i, 't' || (i % 3) FROM generate_series(1, 80) i;

INSERT INTO entity_clusters
SELECT i, CASE WHEN i <= 30 THEN 584 ELSE 585 + (i % 4) END, i, NULL
FROM generate_series(1, 80) i;

INSERT INTO label_maps
SELECT row_number() OVER (), 't' || k, 'c' || c, 's' || s, 'mc' || c, 'ms' || s, '{}'::int[]
FROM generate_series(0, 2) k, generate_series(0, 3) c, generate_series(0, 2) s;

INSERT INTO facts
SELECT
  i,
  1 + (i % 80),
  date '2024-07-01' + (i % 730),
  NULL,
  jsonb_build_object('k0', (1 + i % 10)::text, 'k1', (5 + i % 6)::text),
  jsonb_build_object(
    'mapped', (i % 5 = 0),
    'items', jsonb_build_array(
      jsonb_build_object(
        'cat', 'c' || (i % 4),
        'sub', 's' || (i % 3),
        'flag', (ARRAY['pos','neg','neu'])[1 + i % 3],
        'score', (5 + i % 6)::float8
      )
    )
  )
FROM generate_series(1, 1200) i;

CREATE INDEX facts_eid_idx ON facts (entity_id);
CREATE INDEX facts_sift_col ON facts
  USING sift_col (id, entity_id, event_date, removed_at, doc, notes)
  WITH (
    key_order = 'entity_id, event_date',
    paths = 'doc.* float8, notes.mapped astext, notes.items[]{cat astext, sub astext, flag astext, score float8}',
    buckets = 'doc.*: [6.0, 8.0]; notes.items[].score: [6.0, 8.0]'
  );
ANALYZE entities, entity_clusters, label_maps, facts;

CREATE FUNCTION probe(lbl text, q text, par int, mode text DEFAULT 'seq')
RETURNS TABLE(
  label text, par_w int, sift_nodes int, cte_facts int,
  heap_facts int, parity_ok bool, outcome text, plan_hint text
)
LANGUAGE plpgsql AS $$
DECLARE
  l text; r_pg text; r_sf text; hint text := ''; pg_err bool := false;
BEGIN
  PERFORM set_config('max_parallel_workers_per_gather', par::text, true);
  PERFORM set_config('min_parallel_table_scan_size', '0', true);
  PERFORM set_config('parallel_setup_cost', '0', true);
  PERFORM set_config('parallel_tuple_cost', '0', true);
  PERFORM set_config('enable_parallel_hash', 'off', true);
  PERFORM set_config('seq_page_cost', '20', true);
  PERFORM set_config('random_page_cost', '80', true);
  PERFORM set_config('enable_bitmapscan', CASE WHEN mode = 'seq' THEN 'off' ELSE 'on' END, true);
  PERFORM set_config('enable_indexscan',  CASE WHEN mode = 'seq' THEN 'off' ELSE 'on' END, true);
  PERFORM set_config('enable_hashjoin',   CASE WHEN mode = 'nest' THEN 'off' ELSE 'on' END, true);
  PERFORM set_config('enable_mergejoin',  CASE WHEN mode = 'nest' THEN 'off' ELSE 'on' END, true);
  PERFORM set_config('enable_seqscan',    CASE WHEN mode = 'nest' THEN 'off' ELSE 'on' END, true);

  sift_nodes := 0; cte_facts := 0; heap_facts := 0;
  PERFORM set_config('sift.enable_agg', 'on', true);
  FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    sift_nodes := sift_nodes + (l ~ 'Custom Scan \(Sift Aggregate\)')::int;
    cte_facts  := cte_facts  + (l ~ 'CTE Scan on (base_facts|mapped_rows)\M')::int;
    heap_facts := heap_facts + (l ~ '(Seq Scan|Parallel Seq Scan|Index Scan|Bitmap Heap Scan) on facts\M')::int;
    IF hint = '' AND l ~ '(Custom Scan \(Sift Aggregate\)|Parallel Seq Scan|Seq Scan on facts|Bitmap Heap Scan on facts|Index Scan on facts|CTE Scan on base_facts)' THEN
      hint := btrim(l);
    END IF;
  END LOOP;

  BEGIN
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE format('SELECT coalesce(string_agg(x::text, ''|'' ORDER BY x::text), ''<empty>'') FROM (%s) x', q) INTO r_pg;
  EXCEPTION WHEN OTHERS THEN
    pg_err := true;
    r_pg := SQLSTATE || ' ' || SQLERRM;
  END;
  BEGIN
    PERFORM set_config('sift.enable_agg', 'on', true);
    EXECUTE format('SELECT coalesce(string_agg(x::text, ''|'' ORDER BY x::text), ''<empty>'') FROM (%s) x', q) INTO r_sf;
  EXCEPTION WHEN OTHERS THEN r_sf := SQLSTATE || ' ' || SQLERRM;
  END;

  PERFORM set_config('enable_bitmapscan', 'on', true);
  PERFORM set_config('enable_indexscan',  'on', true);
  PERFORM set_config('enable_hashjoin',   'on', true);
  PERFORM set_config('enable_mergejoin',  'on', true);
  PERFORM set_config('enable_seqscan',    'on', true);
  PERFORM set_config('enable_parallel_hash', 'on', true);
  label := lbl; par_w := par; parity_ok := (r_pg = r_sf);
  outcome := CASE WHEN pg_err THEN 'ERR:' || left(r_pg, 5) WHEN r_pg = '<empty>' THEN 'EMPTY' ELSE 'OK' END;
  plan_hint := left(hint, 48);
  RETURN NEXT;
END $$;

-- Part A: Clean-data baselines and controls (4D-1a, 4D-1b, 4D-2)
SELECT * FROM probe('4D-1a_top_par0_ctrl', $q$
  SELECT split_part(r.key, '_', 1) AS cat, avg((r.value #>> '{}')::float8) AS val, count(DISTINCT f.id) AS n
  FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.removed_at IS NULL
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE removed_at IS NULL AND cluster_id = 584)
    AND (f.doc ->> 'k0')::float8 = 10
  GROUP BY 1
$q$, 0, 'seq')
UNION ALL
SELECT * FROM probe('4D-1a_top_par4_sound', $q$
  SELECT split_part(r.key, '_', 1) AS cat, avg((r.value #>> '{}')::float8) AS val, count(DISTINCT f.id) AS n
  FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.removed_at IS NULL
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE removed_at IS NULL AND cluster_id = 584)
    AND (f.doc ->> 'k0')::float8 = 10
  GROUP BY 1
$q$, 4, 'seq')
UNION ALL
SELECT * FROM probe('4D-1a_subq_par0_green', $q$
  WITH periods AS (
    SELECT * FROM (VALUES
      ('cur',  daterange('2025-07-01', '2026-06-30', '[]')),
      ('prev', daterange('2024-07-01', '2025-06-30', '[]'))
    ) p(period, range)
  ),
  all_dates AS (SELECT period FROM periods),
  base_facts AS (
    SELECT f.id, f.entity_id, f.doc, p.period
    FROM facts f INNER JOIN periods p ON f.event_date <@ p.range
    WHERE f.removed_at IS NULL
      AND ((f.event_date BETWEEN '2025-07-01' AND '2026-06-30') OR (f.event_date BETWEEN '2024-07-01' AND '2025-06-30'))
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE removed_at IS NULL AND cluster_id = 584)
      AND (f.doc ->> 'k0')::float8 = 10
  ),
  parsed AS (
    SELECT bf.id, bf.entity_id, bf.period, split_part(r.key, '_', 1) AS cat, (r.value #>> '{}')::float8 AS val
    FROM base_facts bf CROSS JOIN LATERAL jsonb_each(bf.doc) AS r(key, value)
  )
  SELECT d.period, agg.cat, agg.val, coalesce(agg.n, 0)
  FROM all_dates d
  LEFT JOIN (
    SELECT cat, period, avg(val) AS val, count(DISTINCT id) AS n
    FROM parsed GROUP BY 1, 2
  ) agg ON d.period = agg.period
$q$, 0, 'seq')
UNION ALL
SELECT * FROM probe('4D-1a_subq_par4_sound', $q$
  WITH periods AS (
    SELECT * FROM (VALUES
      ('cur',  daterange('2025-07-01', '2026-06-30', '[]')),
      ('prev', daterange('2024-07-01', '2025-06-30', '[]'))
    ) p(period, range)
  ),
  all_dates AS (SELECT period FROM periods),
  base_facts AS (
    SELECT f.id, f.entity_id, f.doc, p.period
    FROM facts f INNER JOIN periods p ON f.event_date <@ p.range
    WHERE f.removed_at IS NULL
      AND ((f.event_date BETWEEN '2025-07-01' AND '2026-06-30') OR (f.event_date BETWEEN '2024-07-01' AND '2025-06-30'))
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE removed_at IS NULL AND cluster_id = 584)
      AND (f.doc ->> 'k0')::float8 = 10
  ),
  parsed AS (
    SELECT bf.id, bf.entity_id, bf.period, split_part(r.key, '_', 1) AS cat, (r.value #>> '{}')::float8 AS val
    FROM base_facts bf CROSS JOIN LATERAL jsonb_each(bf.doc) AS r(key, value)
  )
  SELECT d.period, agg.cat, agg.val, coalesce(agg.n, 0)
  FROM all_dates d
  LEFT JOIN (
    SELECT cat, period, avg(val) AS val, count(DISTINCT id) AS n
    FROM parsed GROUP BY 1, 2
  ) agg ON d.period = agg.period
$q$, 4, 'seq')
UNION ALL
SELECT * FROM probe('4D-1b_cte_cross_ctrl', $q$
  WITH base_facts AS (
    SELECT f.id, f.entity_id, f.notes
    FROM facts f
    WHERE f.removed_at IS NULL
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE removed_at IS NULL AND cluster_id = 584)
      AND (f.doc ->> 'k0')::float8 = 10
  )
  SELECT it.cat, count(bf.id) AS n
  FROM base_facts bf
  CROSS JOIN LATERAL (SELECT cat, score FROM jsonb_to_recordset(bf.notes['items']) AS x(cat text, sub text, flag text, score float8) WHERE score IS NOT NULL) it
  GROUP BY 1
  UNION ALL
  SELECT NULL::text, count(bf.id)
  FROM base_facts bf
  CROSS JOIN LATERAL (SELECT cat, score FROM jsonb_to_recordset(bf.notes['items']) AS x(cat text, sub text, flag text, score float8) WHERE score IS NOT NULL) it
$q$, 0, 'seq')
UNION ALL
SELECT * FROM probe('4D-2_arm2_resid_cut', $q$
  WITH entities_s AS NOT MATERIALIZED (
    SELECT e.id, e.kind FROM entities e
    WHERE e.id IN (SELECT entity_id FROM entity_clusters WHERE removed_at IS NULL AND cluster_id = 584)
  ),
  periods AS (
    SELECT * FROM (VALUES
      ('cur',  daterange('2025-07-01', '2026-06-30', '[]')),
      ('prev', daterange('2024-07-01', '2025-06-30', '[]'))
    ) p(period, range)
  )
  SELECT f.id, f.entity_id, p.period, m.cat, avg(m.score) AS score,
         count(f.id) FILTER (WHERE m.flag = 'pos') AS pos_n
  FROM facts f
  INNER JOIN periods p ON f.event_date <@ p.range
  INNER JOIN entities_s e ON e.id = f.entity_id
  INNER JOIN LATERAL (
    SELECT
      CASE WHEN jsonb_exists(f.notes, 'mapped') THEN it.src_cat ELSE lm.out_cat END AS cat,
      it.flag, it.score
    FROM LATERAL (
      SELECT cat AS src_cat, sub AS src_sub, flag, score
      FROM jsonb_to_recordset(f.notes['items']) AS x(cat text, sub text, flag text, score float8)
      WHERE score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT out_cat FROM label_maps
      WHERE coalesce(scope_ids, '{}'::int[]) = '{}'::int[]
        AND out_cat IS NOT NULL
        AND label_maps.kind = e.kind
        AND label_maps.src_cat = it.src_cat
        AND label_maps.src_sub = it.src_sub
        AND NOT jsonb_exists(f.notes, 'mapped')
      LIMIT 1
    ) lm ON true
  ) m ON true
  WHERE f.removed_at IS NULL
    AND ((f.event_date BETWEEN '2025-07-01' AND '2026-06-30') OR (f.event_date BETWEEN '2024-07-01' AND '2025-06-30'))
    AND EXISTS (SELECT 1 FROM jsonb_to_recordset(f.notes['items']) AS j(flag text) WHERE j.flag = 'neg')
    AND m.cat IS NOT NULL
  GROUP BY 1, 2, 3, 4
$q$, 0, 'nest');

-- Part B: Exception-ordering soundness tests + Neon Track 4C-2 Bug #3
CREATE INDEX facts_dt_idx ON facts (event_date);

INSERT INTO facts VALUES
  (999901, 1, date '2025-08-01', NULL, '{"k0": "10", "k1": "bad_sub"}', '{"mapped": true, "items": [{"cat": "c0", "sub": "s0", "flag": "neg", "score": 1e308}]}'),
  (999902, 1, date '2025-08-02', NULL, '{"k0": "10", "k1": "9"}',       '{"mapped": true, "items": [{"cat": "c0", "sub": "s0", "flag": "neg", "score": 1e308}]}'),
  (999903, 1, date '2025-08-03', NULL, '{"k0": "bad_k0", "k1": "9"}',   '{"mapped": true, "items": []}'),
  (999904, 1, date '2023-01-01', NULL, '{"k0": "10", "k1": "9"}',       '{"mapped": true, "items": "not_an_array"}');

ANALYZE facts;

SELECT * FROM probe('4D-1_sound_empty_dim', $q$
  SELECT split_part(r.key, '_', 1) AS cat, count(*)
  FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.removed_at IS NULL
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE removed_at IS NULL AND cluster_id = 999999)
    AND (f.doc ->> 'k0')::float8 = 10
  GROUP BY 1
$q$, 0, 'seq')
UNION ALL
SELECT * FROM probe('4D-1_sound_cte_ovf_vs_where', $q$
  WITH base_facts AS (
    SELECT f.id, f.entity_id, f.notes
    FROM facts f
    WHERE f.removed_at IS NULL
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE removed_at IS NULL AND cluster_id = 584)
      AND (f.doc ->> 'k0')::float8 = 10
  )
  SELECT it.cat, avg(it.score) AS avg_s
  FROM base_facts bf
  CROSS JOIN LATERAL (SELECT cat, score FROM jsonb_to_recordset(bf.notes['items']) AS x(cat text, sub text, flag text, score float8) WHERE score IS NOT NULL) it
  GROUP BY 1
  UNION ALL
  SELECT NULL::text, count(bf.id)::float8
  FROM base_facts bf
  CROSS JOIN LATERAL (SELECT cat, score FROM jsonb_to_recordset(bf.notes['items']) AS x(cat text, sub text, flag text, score float8) WHERE score IS NOT NULL) it
$q$, 0, 'seq')
UNION ALL
SELECT * FROM probe('4D-1_sound_cte_subcast', $q$
  WITH base_facts AS (
    SELECT f.id, f.entity_id, f.doc
    FROM facts f
    WHERE f.removed_at IS NULL
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE removed_at IS NULL AND cluster_id = 584)
      AND (f.doc ->> 'k0')::float8 = 10
  )
  SELECT r.key, avg((r.value #>> '{}')::float8)
  FROM base_facts bf CROSS JOIN LATERAL jsonb_each(bf.doc) AS r(key, value)
  GROUP BY 1
  UNION ALL
  SELECT 'cnt', count(*)::float8
  FROM base_facts bf
$q$, 0, 'seq')
UNION ALL
-- Neon 4C-2 Bug #3: RANGE dim driving parameterized Index Scan on facts(event_date)
-- drops dirty row 999904 (2023-01-01) before EXISTS(jsonb_to_recordset): must NOT raise 22023
SELECT * FROM probe('4C-2_neon3_range_cut_only', $q$
  WITH periods AS (
    SELECT * FROM (VALUES
      ('cur',  date '2025-07-01', date '2026-06-30'),
      ('prev', date '2024-07-01', date '2025-06-30')
    ) p(period, lo, hi)
  )
  SELECT p.period, split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM facts f
  INNER JOIN periods p ON f.event_date >= p.lo AND f.event_date <= p.hi
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.removed_at IS NULL
    AND EXISTS (SELECT 1 FROM jsonb_to_recordset(f.notes['items']) AS j(flag text) WHERE j.flag = 'neg')
  GROUP BY 1, 2
$q$, 0, 'nest')
UNION ALL
-- Neon 4C-2 Bug #3 with EQUI dim + RANGE dim where Index Scan on facts(event_date) is parameterized by periods
SELECT * FROM probe('4C-2_neon3_range_equi_cut', $q$
  WITH periods AS (
    SELECT * FROM (VALUES
      ('cur',  date '2025-07-01', date '2026-06-30'),
      ('prev', date '2024-07-01', date '2025-06-30')
    ) p(period, lo, hi)
  )
  SELECT p.period, e.kind, split_part(r.key, '_', 1) AS cat, count(*) AS n
  FROM facts f
  INNER JOIN entities e ON e.id = f.entity_id
  INNER JOIN periods p ON f.event_date >= p.lo AND f.event_date <= p.hi
  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
  WHERE f.removed_at IS NULL
    AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE removed_at IS NULL AND cluster_id = 584)
    AND EXISTS (SELECT 1 FROM jsonb_to_recordset(f.notes['items']) AS j(flag text) WHERE j.flag = 'neg')
  GROUP BY 1, 2, 3
$q$, 0, 'nest')
UNION ALL
-- Soundness: correlated LATERAL subquery and volatile subquery must keep PG plan for SAGG_EMPTY_FIRST
SELECT * FROM probe('4D-1a_sound_corr_subq', $q$
  SELECT d.cid, agg.cat, agg.n
  FROM (VALUES (999999), (584)) d(cid)
  LEFT JOIN LATERAL (
    SELECT split_part(r.key, '_', 1) AS cat, count(*) AS n
    FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
    WHERE f.removed_at IS NULL
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE removed_at IS NULL AND cluster_id = d.cid)
      AND (f.doc ->> 'k0')::float8 = 10
    GROUP BY 1
  ) agg ON true
$q$, 0, 'seq')
UNION ALL
SELECT * FROM probe('4D-1a_sound_vol_subq', $q$
  SELECT d.period, agg.cat, agg.n
  FROM (VALUES ('cur'), ('prev')) d(period)
  LEFT JOIN (
    SELECT split_part(r.key, '_', 1) AS cat, count(*) AS n
    FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
    WHERE f.removed_at IS NULL
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE removed_at IS NULL AND cluster_id = 999999)
      AND (f.doc ->> 'k0')::float8 = 10
      AND random() >= -1
    GROUP BY 1
  ) agg ON true
$q$, 0, 'seq');

-- Part C: Neon 4D live repros (NULLIF join key, inverted/empty range bounds, guarded raising dim,
-- and nested SubPlan / InitPlan soundness for SAGG_EMPTY_FIRST) on both sift_col and sift_table.
CREATE TABLE t_fact_col (
  id int PRIMARY KEY,
  k int NOT NULL,
  dt date NOT NULL,
  s text NOT NULL,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO t_fact_col
SELECT g, 1 + (g % 5), date '2025-08-01', CASE WHEN g = 1000 THEN 'bad' ELSE g::text END, '{"a":1}'::jsonb
FROM generate_series(1, 2000) g;
CREATE INDEX t_fact_col_idx ON t_fact_col USING sift_col (id, k, dt, s, doc) WITH (paths = 'doc.* float8');

CREATE TABLE t_fact_tbl (
  id int PRIMARY KEY,
  k int NOT NULL,
  dt date NOT NULL,
  s text NOT NULL,
  doc jsonb NOT NULL
) USING sift_table;
SELECT sift.table_set_paths('t_fact_tbl', 'doc', 'doc.* float8');
INSERT INTO t_fact_tbl SELECT * FROM t_fact_col;
DO $$ BEGIN PERFORM sift.table_maintain('t_fact_tbl'); END $$;

CREATE TABLE t_dim_raise (k int NOT NULL, bad text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO t_dim_raise SELECT g, CASE WHEN g = 1 THEN 'bad' ELSE g::text END FROM generate_series(1, 500) g;
ANALYZE t_fact_col, t_fact_tbl, t_dim_raise;

CREATE FUNCTION neon_chk(lbl text, q text, force bool DEFAULT false, def_cost bool DEFAULT false)
RETURNS TABLE(label text, sift_nodes int, pg_out text, sift_out text, parity_ok bool)
LANGUAGE plpgsql AS $$
DECLARE
  l text;
BEGIN
  PERFORM set_config('jit', 'off', true);
  PERFORM set_config('max_parallel_workers_per_gather', '0', true);
  PERFORM set_config('seq_page_cost', CASE WHEN def_cost THEN '1' ELSE '20' END, true);
  PERFORM set_config('random_page_cost', CASE WHEN def_cost THEN '4' ELSE '80' END, true);
  PERFORM set_config('sift.agg_force', CASE WHEN force THEN 'on' ELSE 'off' END, true);

  sift_nodes := 0;
  PERFORM set_config('sift.enable_agg', 'on', true);
  BEGIN
    FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
      sift_nodes := sift_nodes + (l ~ 'Custom Scan \(Sift Aggregate\)')::int;
    END LOOP;
  EXCEPTION WHEN OTHERS THEN
    sift_nodes := 0;
  END;

  BEGIN
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE format('SELECT coalesce(string_agg(x::text, ''|'' ORDER BY x::text), ''<empty>'') FROM (%s) x', q) INTO pg_out;
  EXCEPTION WHEN OTHERS THEN
    pg_out := 'ERR:' || SQLSTATE;
  END;
  BEGIN
    PERFORM set_config('sift.enable_agg', 'on', true);
    EXECUTE format('SELECT coalesce(string_agg(x::text, ''|'' ORDER BY x::text), ''<empty>'') FROM (%s) x', q) INTO sift_out;
  EXCEPTION WHEN OTHERS THEN
    sift_out := 'ERR:' || SQLSTATE;
  END;

  PERFORM set_config('sift.agg_force', 'off', true);
  label := lbl;
  parity_ok := (pg_out = sift_out);
  RETURN NEXT;
END $$;

SELECT * FROM neon_chk('reproA_nullif_col', $q$
  SELECT count(*) FROM t_fact_col f
  INNER JOIN (VALUES (1), (1)) v(x) ON f.k = NULLIF(v.x, 1)
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
  WHERE f.s::int = 1
$q$)
UNION ALL
SELECT * FROM neon_chk('reproA_nullif_tbl', $q$
  SELECT count(*) FROM t_fact_tbl f
  INNER JOIN (VALUES (1), (1)) v(x) ON f.k = NULLIF(v.x, 1)
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
  WHERE f.s::int = 1
$q$)
UNION ALL
SELECT * FROM neon_chk('reproB_inv_bounds_col', $q$
  SELECT count(*) FROM t_fact_col f
  INNER JOIN (VALUES ('p1', DATE '2026-01-01', DATE '2025-01-01'), ('p2', DATE '2026-02-01', DATE '2025-02-01')) p(period, lo, hi)
    ON f.dt >= p.lo AND f.dt <= p.hi
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
  WHERE f.s::int = 1
$q$)
UNION ALL
SELECT * FROM neon_chk('reproB_inv_bounds_tbl', $q$
  SELECT count(*) FROM t_fact_tbl f
  INNER JOIN (VALUES ('p1', DATE '2026-01-01', DATE '2025-01-01'), ('p2', DATE '2026-02-01', DATE '2025-02-01')) p(period, lo, hi)
    ON f.dt >= p.lo AND f.dt <= p.hi
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
  WHERE f.s::int = 1
$q$)
UNION ALL
SELECT * FROM neon_chk('reproB_empty_daterange_col', $q$
  SELECT count(*) FROM t_fact_col f
  INNER JOIN (VALUES ('e1', 'empty'::daterange), ('e2', daterange('2025-07-01', '2025-07-01', '()'))) p(period, rng)
    ON f.dt <@ p.rng
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
  WHERE f.s::int = 1
$q$)
UNION ALL
SELECT * FROM neon_chk('reproB_empty_daterange_tbl', $q$
  SELECT count(*) FROM t_fact_tbl f
  INNER JOIN (VALUES ('e1', 'empty'::daterange), ('e2', daterange('2025-07-01', '2025-07-01', '()'))) p(period, rng)
    ON f.dt <@ p.rng
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
  WHERE f.s::int = 1
$q$)
UNION ALL
SELECT * FROM neon_chk('reproB_inv_daterange_lit_col', $q$
  SELECT count(*) FROM t_fact_col f
  INNER JOIN (VALUES ('e1', daterange('2026-01-01', '2025-01-01', '[]'))) p(period, rng)
    ON f.dt <@ p.rng
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
  WHERE f.s::int = 1
$q$)
UNION ALL
SELECT * FROM neon_chk('reproC_guard_nullif_col', $q$
  SELECT count(*) FROM t_fact_col f
  INNER JOIN (VALUES (1), (1)) v(x) ON f.k = NULLIF(v.x, 1)
  INNER JOIN (SELECT DISTINCT k FROM t_dim_raise WHERE bad::int > 0) dr ON f.k = dr.k
$q$, true)
UNION ALL
SELECT * FROM neon_chk('reproC_guard_nullif_tbl', $q$
  SELECT count(*) FROM t_fact_tbl f
  INNER JOIN (VALUES (1), (1)) v(x) ON f.k = NULLIF(v.x, 1)
  INNER JOIN (SELECT DISTINCT k FROM t_dim_raise WHERE bad::int > 0) dr ON f.k = dr.k
$q$, true)
UNION ALL
SELECT * FROM neon_chk('4D-1a_valid_bounds_col', $q$
  SELECT p.period, count(*) FROM t_fact_col f
  INNER JOIN (VALUES ('cur', DATE '2025-07-01', DATE '2026-06-30'), ('prev', DATE '2024-07-01', DATE '2025-06-30')) p(period, lo, hi)
    ON f.dt >= p.lo AND f.dt <= p.hi
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
  WHERE f.s <> 'bad'
  GROUP BY 1
$q$)
UNION ALL
SELECT * FROM neon_chk('hardening_nested_subplan_corr', $q$
  SELECT d.cid, agg.cat, agg.n
  FROM (VALUES (999999), (584)) d(cid)
  LEFT JOIN LATERAL (
    SELECT split_part(r.key, '_', 1) AS cat, count(*) AS n
    FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
    WHERE f.removed_at IS NULL
      AND f.entity_id IN (
        SELECT e.id FROM entities e
        WHERE e.id IN (SELECT ec.entity_id FROM entity_clusters ec WHERE ec.removed_at IS NULL AND ec.cluster_id = d.cid)
      )
      AND (f.doc ->> 'k0')::float8 = 10
    GROUP BY 1
  ) agg ON true
$q$)
UNION ALL
SELECT * FROM neon_chk('hardening_nested_initplan_vol', $q$
  SELECT d.period, agg.cat, agg.n
  FROM (VALUES ('cur'), ('prev')) d(period)
  LEFT JOIN (
    SELECT split_part(r.key, '_', 1) AS cat, count(*) AS n
    FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
    WHERE f.removed_at IS NULL
      AND f.entity_id IN (
        SELECT e.id FROM entities e
        WHERE e.id = (SELECT CASE WHEN random() >= -1 THEN -1 END)
      )
      AND (f.doc ->> 'k0')::float8 = 10
    GROUP BY 1
  ) agg ON true
$q$);

-- Bonus Neon repros 1A & 1B: PG 18 B-tree Skip Scan on non-leading column and sift_col dim Bitmap Index Scan
-- must both recognize raising Index Cond operands (22012 parity, never silently returning 0 rows).
CREATE TABLE dim_skip_bt (
  low_card int NOT NULL,
  b int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO dim_skip_bt SELECT g % 2, g FROM generate_series(1, 5000) g;
CREATE INDEX dim_skip_bt_idx ON dim_skip_bt (low_card, b);

CREATE TABLE dim_skip_col (
  low_card int NOT NULL,
  b int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO dim_skip_col SELECT g % 2, g FROM generate_series(1, 5000) g;
CREATE INDEX dim_skip_col_idx ON dim_skip_col USING sift_col (low_card, b);

CREATE TABLE f_skip (
  id int PRIMARY KEY,
  denom int NOT NULL,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO f_skip VALUES (1, 0, '{"a":1}');
CREATE INDEX f_skip_col ON f_skip USING sift_col (id, denom, doc) WITH (paths = 'doc.* float8');
ANALYZE dim_skip_bt, dim_skip_col, f_skip;
DELETE FROM dim_skip_bt;
DELETE FROM dim_skip_col;

SELECT * FROM neon_chk('repro1A_btree_skip_scan_22012', $q$
  SELECT count(*) FROM f_skip f
  JOIN dim_skip_bt d ON d.b = ANY (ARRAY[1000 / f.denom, -1])
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
$q$, true, true)
UNION ALL
SELECT * FROM neon_chk('repro1B_sift_col_dim_22012', $q$
  SELECT count(*) FROM f_skip f
  JOIN dim_skip_col d ON d.b = ANY (ARRAY[1000 / f.denom, -1])
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
$q$, true, false);

-- Part D: Neon 4D-2 blocking repros (uncovered period dim cut_equi_only, continuous tsrange/tstzrange emptiness) on F2 and F1
DO $$ BEGIN
  IF current_setting('sift.test_limits', true) IS NOT NULL THEN
    PERFORM set_config('sift.test_limits', 'f2_granule_rows=256', true);
  END IF;
END $$;

CREATE TABLE d_one (k int PRIMARY KEY) WITH (autovacuum_enabled = false);
INSERT INTO d_one VALUES (1);

CREATE TABLE f_cut_period_f2 (
  id int PRIMARY KEY,
  k int NOT NULL,
  dt date NOT NULL,
  ts timestamp NOT NULL,
  tstz timestamptz NOT NULL,
  s text NOT NULL,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO f_cut_period_f2
SELECT g, 1 + (g % 5),
  CASE WHEN g = 2400 THEN date '2023-01-01' ELSE date '2025-08-01' END,
  CASE WHEN g = 2400 THEN timestamp '2023-01-01 00:00:00' ELSE timestamp '2025-08-01 00:00:00' END,
  CASE WHEN g = 2400 THEN timestamptz '2023-01-01 00:00:00+00' ELSE timestamptz '2025-08-01 00:00:00+00' END,
  CASE WHEN g = 2400 THEN 'bad' ELSE g::text END,
  '{"a":1}'::jsonb
FROM generate_series(1, 2500) g;
UPDATE f_cut_period_f2 SET k = 1 WHERE id = 2400;
CREATE INDEX f_cut_period_f2_k_idx ON f_cut_period_f2 (k);
CREATE INDEX f_cut_period_f2_sift ON f_cut_period_f2 USING sift_col (id, k, dt, ts, tstz, s, doc)
  WITH (key_order = 'dt', paths = 'doc.* float8');

DO $$ BEGIN
  IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
    PERFORM set_config('sift.test_create_format1', 'on', true);
  END IF;
END $$;
CREATE TABLE f_cut_period_f1 (LIKE f_cut_period_f2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO f_cut_period_f1 SELECT * FROM f_cut_period_f2;
CREATE INDEX f_cut_period_f1_sift ON f_cut_period_f1 USING sift_col (id, k, dt, ts, tstz, s, doc)
  WITH (paths = 'doc.* float8');
DO $$ BEGIN
  IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
    PERFORM set_config('sift.test_create_format1', 'off', true);
  END IF;
END $$;

ANALYZE d_one, f_cut_period_f2, f_cut_period_f1;

SELECT * FROM neon_chk('repro_cut_equi_period_bounds_f2_22P02', $q$
  SELECT p.period, count(*) FROM f_cut_period_f2 f
  JOIN d_one d ON f.k = d.k
  JOIN (VALUES ('cur', date '2025-07-01', date '2026-06-30'), ('prev', date '2024-07-01', date '2025-06-30')) p(period, lo, hi)
    ON f.dt >= p.lo AND f.dt <= p.hi
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
  WHERE f.s::int > 0
  GROUP BY 1
$q$)
UNION ALL
SELECT * FROM neon_chk('repro_cut_equi_period_range_f2_22P02', $q$
  SELECT p.period, count(*) FROM f_cut_period_f2 f
  JOIN d_one d ON f.k = d.k
  JOIN (VALUES ('cur', daterange('2025-07-01', '2026-06-30', '[]')), ('prev', daterange('2024-07-01', '2025-06-30', '[]'))) p(period, rng)
    ON f.dt <@ p.rng
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
  WHERE f.s::int > 0
  GROUP BY 1
$q$)
UNION ALL
SELECT * FROM neon_chk('repro_cut_equi_period_bounds_f1_22P02', $q$
  SELECT p.period, count(*) FROM f_cut_period_f1 f
  JOIN d_one d ON f.k = d.k
  JOIN (VALUES ('cur', date '2025-07-01', date '2026-06-30'), ('prev', date '2024-07-01', date '2025-06-30')) p(period, lo, hi)
    ON f.dt >= p.lo AND f.dt <= p.hi
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
  WHERE f.s::int > 0
  GROUP BY 1
$q$)
UNION ALL
SELECT * FROM neon_chk('repro_cut_equi_period_range_f1_22P02', $q$
  SELECT p.period, count(*) FROM f_cut_period_f1 f
  JOIN d_one d ON f.k = d.k
  JOIN (VALUES ('cur', daterange('2025-07-01', '2026-06-30', '[]')), ('prev', daterange('2024-07-01', '2025-06-30', '[]'))) p(period, rng)
    ON f.dt <@ p.rng
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
  WHERE f.s::int > 0
  GROUP BY 1
$q$)
UNION ALL
SELECT * FROM neon_chk('repro_tsrange_1us_open_f2_22P02', $q$
  SELECT count(*) FROM f_cut_period_f2 f
  JOIN d_one d ON f.k = d.k
  JOIN (VALUES ('e1', tsrange('2025-07-01 00:00:00', '2025-07-01 00:00:00.000001', '()')),
               ('e2', tsrange('2025-08-01 00:00:00', '2025-08-01 00:00:00.000001', '()'))) p(period, rng)
    ON f.ts <@ p.rng
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
  WHERE f.s::int > 0
$q$)
UNION ALL
SELECT * FROM neon_chk('repro_tsrange_1us_open_f1_22P02', $q$
  SELECT count(*) FROM f_cut_period_f1 f
  JOIN d_one d ON f.k = d.k
  JOIN (VALUES ('e1', tsrange('2025-07-01 00:00:00', '2025-07-01 00:00:00.000001', '()')),
               ('e2', tsrange('2025-08-01 00:00:00', '2025-08-01 00:00:00.000001', '()'))) p(period, rng)
    ON f.ts <@ p.rng
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
  WHERE f.s::int > 0
$q$)
UNION ALL
SELECT * FROM neon_chk('repro_tsrange_inf_open_f2_22P02', $q$
  SELECT count(*) FROM f_cut_period_f2 f
  JOIN d_one d ON f.k = d.k
  JOIN (VALUES ('e1', tsrange('infinity', NULL, '()')), ('e2', tsrange(NULL, '-infinity', '()'))) p(period, rng)
    ON f.ts <@ p.rng
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
  WHERE f.s::int > 0
$q$)
UNION ALL
SELECT * FROM neon_chk('repro_tsrange_inf_open_f1_22P02', $q$
  SELECT count(*) FROM f_cut_period_f1 f
  JOIN d_one d ON f.k = d.k
  JOIN (VALUES ('e1', tsrange('infinity', NULL, '()')), ('e2', tsrange(NULL, '-infinity', '()'))) p(period, rng)
    ON f.ts <@ p.rng
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
  WHERE f.s::int > 0
$q$)
UNION ALL
SELECT * FROM neon_chk('repro_tstzrange_1us_open_f2_22P02', $q$
  SELECT count(*) FROM f_cut_period_f2 f
  JOIN d_one d ON f.k = d.k
  JOIN (VALUES ('e1', tstzrange('2025-07-01 00:00:00+00', '2025-07-01 00:00:00.000001+00', '()')),
               ('e2', tstzrange('2025-08-01 00:00:00+00', '2025-08-01 00:00:00.000001+00', '()'))) p(period, rng)
    ON f.tstz <@ p.rng
  CROSS JOIN LATERAL jsonb_each(f.doc) r(key, value)
  WHERE f.s::int > 0
$q$);

ROLLBACK;

-- A private hash join under Gather prefetches from the fact scan once per participant.
\pset format unaligned
SET max_parallel_maintenance_workers = 0;
\ir test/common/sql/agg/base.sql

CREATE TABLE pref_members (entity_id int PRIMARY KEY, group_id int NOT NULL, deleted_at timestamp)
WITH (parallel_workers = 0);
CREATE UNIQUE INDEX pref_members_active ON pref_members (entity_id, group_id) WHERE deleted_at IS NULL;
INSERT INTO pref_members VALUES (1, 1, NULL);

CREATE TABLE pref_facts (id int, entity_id int NOT NULL, day date, doc jsonb, padding text STORAGE PLAIN)
WITH (parallel_workers = 2);
INSERT INTO pref_facts
SELECT i, i, date '2025-01-01', jsonb_build_object('val', CASE WHEN i = 1 THEN '10' ELSE 'bad' END), repeat('x', 5000)
FROM generate_series(1, 702) i;
CREATE INDEX pref_facts_sift ON pref_facts USING sift_col (id, entity_id, day, doc)
WITH (key_order = 'entity_id, day', paths = 'doc.* float8',
      scope = 'group_id: entity_id -> pref_members(entity_id, group_id) using pref_members_active max_multiplicity(3)');
ANALYZE pref_facts, pref_members;

CREATE FUNCTION pg_temp.has_private_parallel_hash(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
  EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO plan;
  RETURN jsonb_path_exists(plan, 'lax $.** ? (@."Node Type" == "Gather" && @.Plans[0]."Node Type" == "Hash Join"
    && @.Plans[0]."Parallel Aware" == false && @.Plans[0].Plans[0]."Node Type" == "Seq Scan"
    && @.Plans[0].Plans[0]."Parallel Aware" == true && @.Plans[0].Plans[0]."Relation Name" == "pref_facts")');
END $$;

BEGIN;
SET LOCAL enable_parallel_hash = off;
SET LOCAL enable_nestloop = off;
SET LOCAL enable_mergejoin = off;
SET LOCAL synchronize_seqscans = off;
SET LOCAL parallel_leader_participation = off;
SET LOCAL min_parallel_table_scan_size = 0;
SET LOCAL parallel_setup_cost = 0;
SET LOCAL parallel_tuple_cost = 50;
SET LOCAL cpu_tuple_cost = 1;
SET LOCAL seq_page_cost = 20;
SET LOCAL random_page_cost = 80;

SELECT $q$
  SELECT p.period, e.key, count(*)
  FROM pref_facts f
  JOIN (VALUES ('cur', daterange('2025-01-01', '2026-01-01')),
               ('prev', daterange('2024-01-01', '2025-01-01'))) p(period, days) ON f.day <@ p.days
  CROSS JOIN LATERAL jsonb_each(f.doc) e
  WHERE f.entity_id IN (SELECT entity_id FROM pref_members WHERE deleted_at IS NULL AND group_id IN (1))
    AND CAST((f.doc ->> 'val') AS float) = 10
  GROUP BY 1, 2
$q$ AS q \gset

SELECT replace(:'q', 'group_id IN (1)', 'group_id IN (2)') AS empty_q \gset

SET LOCAL max_parallel_workers_per_gather = 0;
SELECT pushed(:'q') AS sift, left(runq(:'q', false), 9) AS nonempty, runq(:'q', false) = runq(:'q', true) AS same;
SELECT runq(:'empty_q', false) AS empty_good_prefix, runq(:'empty_q', false) = runq(:'empty_q', true) AS same;

SET LOCAL max_parallel_workers_per_gather = 2;
SET LOCAL sift.enable_agg = off;
SELECT pg_temp.has_private_parallel_hash(:'q') AS nonempty_hash, pg_temp.has_private_parallel_hash(:'empty_q') AS empty_hash;
SELECT pushed(:'q') AS sift, left(runq(:'q', false), 9) AS nonempty, runq(:'q', false) = runq(:'q', true) AS same;

SET LOCAL max_parallel_workers = 0;
SELECT runq(:'empty_q', false) AS empty_good_prefix, runq(:'empty_q', false) = runq(:'empty_q', true) AS same;

UPDATE pref_facts SET doc = '{"val": "bad"}' WHERE id = 1;
SELECT left(runq(:'empty_q', false), 9) AS empty_bad_prefix, runq(:'empty_q', false) = runq(:'empty_q', true) AS same;
ROLLBACK;

DROP TABLE pref_facts, pref_members;
BEGIN;
SET LOCAL sift.agg_force = on;
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL enable_mergejoin = off;
SET LOCAL enable_nestloop = off;
CREATE TABLE null_facts (dim_id int, x float8);
INSERT INTO null_facts SELECT i, CASE WHEN i = 1 THEN 2 ELSE 0 END FROM generate_series(1, 50) i;
CREATE INDEX null_facts_sift ON null_facts USING sift_col (dim_id, x);
CREATE TABLE dim_null (id int);
INSERT INTO dim_null SELECT NULL FROM generate_series(1, 5000);
ANALYZE null_facts, dim_null;

SELECT $q$SELECT count(*) FROM null_facts f JOIN dim_null m ON m.id = f.dim_id WHERE 1.0 / f.x = 0.5$q$ AS q \gset
SET LOCAL sift.enable_agg = off;
EXPLAIN (COSTS OFF) :q;
SET LOCAL sift.enable_agg = on;
SELECT pushed(:'q') AS pushed, runq(:'q', false) AS postgres, runq(:'q', true) = runq(:'q', false) AS same;
DELETE FROM dim_null;
SELECT runq(:'q', false) AS postgres, runq(:'q', true) = runq(:'q', false) AS same;

TRUNCATE dim_null;
INSERT INTO dim_null VALUES (NULL);
ANALYZE dim_null;
SET LOCAL sift.enable_agg = off;
EXPLAIN (COSTS OFF) :q;
SET LOCAL sift.enable_agg = on;
SELECT pushed(:'q') AS pushed, runq(:'q', false) AS postgres, runq(:'q', true) = runq(:'q', false) AS same;

TRUNCATE null_facts;
INSERT INTO null_facts SELECT i, 0 FROM generate_series(1, 50) i;
ANALYZE null_facts;
SELECT pushed(:'q') AS pushed, runq(:'q', false) AS postgres, runq(:'q', true) = runq(:'q', false) AS same;

SET LOCAL enable_hashjoin = off;
SET LOCAL enable_nestloop = on;
SELECT $q$
  SELECT count(*) FROM dim_null m
  LEFT JOIN (SELECT dim_id FROM null_facts WHERE 1.0 / x = 0.5) f ON m.id = f.dim_id
$q$ AS q \gset
SELECT pushed(:'q') AS pushed, runq(:'q', false) AS postgres, runq(:'q', true) = runq(:'q', false) AS same;
DELETE FROM dim_null;
SELECT pushed(:'q') AS pushed, runq(:'q', false) AS postgres, runq(:'q', true) = runq(:'q', false) AS same;
ROLLBACK;

DROP FUNCTION outcome(text, bool), runs_in_scan(text), runq(text, bool), pushed(text);
