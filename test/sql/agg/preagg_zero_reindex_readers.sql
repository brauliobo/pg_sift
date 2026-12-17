-- Track 10D-A: Zero-reindex preagg readers (map_preagg & two_preagg)
--   Gap A: GROUPING SETS + SAGG_GROUPING + ldim_keys_unique
--   Gap B: quarter & year coarsening over SIFT_PDIM_MONTH (shifted & bare)
--   Gap C: jexpr & SVD_PG_EXPR derives + SVEC_DATUM keys in two_preagg, fact-attr derives in map_preagg
--   Gap D: SubPlan-bearing non-volatile non-raising jexpr / SVD_PG_EXPR
--   Adversarial N1..N4: dropped slot0 key, overlapping lookup dim + GROUPING SETS, week/non-UTC TZ, raising SubPlan
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';

CREATE TABLE t10d_entities (
  id int PRIMARY KEY,
  city text,
  etype text,
  cc text
) WITH (autovacuum_enabled = false);
INSERT INTO t10d_entities VALUES
  (1, 'alpha', 'h1', 'US'),
  (2, 'alpha', 'h2', 'US'),
  (3, 'beta',  'h1', 'DE'),
  (4, 'beta',  'h2', 'FR');

CREATE TABLE t10d_ref_cc (code text PRIMARY KEY) WITH (autovacuum_enabled = false);
INSERT INTO t10d_ref_cc VALUES ('US'), ('DE');

CREATE TABLE t10d_group_members (
  group_id int NOT NULL,
  entity_id int NOT NULL,
  deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX t10d_gm_active ON t10d_group_members (entity_id, group_id) WHERE deleted_at IS NULL;
INSERT INTO t10d_group_members VALUES (10, 1, NULL), (10, 2, NULL), (10, 3, NULL);

CREATE TABLE t10d_facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  src_id int NOT NULL,
  seg text,
  event_date date NOT NULL,
  deleted_at timestamp,
  metrics jsonb,
  doc jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO t10d_facts
SELECT
  g,
  1 + ((g - 1) % 4),
  1 + ((g - 1) % 3),
  CASE (g % 2) WHEN 0 THEN 's0' ELSE 's1' END,
  DATE '2025-01-01' + ((g * 7) % 360),
  NULL,
  jsonb_build_object(
    'overall', round((5.0 + (g % 6))::numeric, 1),
    'cat1_sub1', round((4.0 + (g % 7))::numeric, 1)
  ),
  jsonb_build_object(
    'lang', CASE (g % 3) WHEN 0 THEN 'en' WHEN 1 THEN 'es' ELSE 'de' END,
    'items', jsonb_build_array(
      jsonb_build_object('cat', 'c1', 'sub', 'u1', 'pol', CASE (g % 3) WHEN 0 THEN 'pos' WHEN 1 THEN 'neg' ELSE 'neu' END, 'score', (5.0 + (g % 6))::float8),
      jsonb_build_object('cat', 'c2', 'sub', 'u2', 'pol', 'pos', 'score', (6.0 + (g % 5))::float8)
    )
  )
FROM generate_series(1, 12000) g;

VACUUM (FREEZE, ANALYZE) t10d_entities, t10d_ref_cc, t10d_group_members, t10d_facts;

CREATE INDEX t10d_facts_sift ON t10d_facts USING sift_col
  (id, entity_id, src_id, seg, event_date, deleted_at, metrics, doc)
WITH (
  key_order = 'entity_id, event_date',
  paths = 'metrics.* float8, doc.lang astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
  buckets = 'metrics.*: [6.0, 8.0]; doc.items[].score: [6.0, 8.0]',
  scope = 'group_id: entity_id -> t10d_group_members(entity_id, group_id) using t10d_gm_active max_multiplicity(3)'
);
ANALYZE t10d_facts;

CREATE FUNCTION pg_temp.check_10d_pr(
  tag text,
  q text,
  want_mode text,      -- 'map' | 'two' | 'none'
  want_preagg bool
) RETURNS TABLE(label text, parity_ok bool, plan_ok bool)
LANGUAGE plpgsql AS $$
DECLARE
  l text;
  stored_agg int := 0;
  two_pre int := 0;
  has_two bool := false;
  has_scope_summary bool := false;
  gran_scanned int := 0;
  diff bigint := 0;
  is_f1 bool := coalesce(current_setting('sift.test_create_format1', true), 'off') = 'on';
  has_scope bool := current_setting('sift.agg_scope', true) IS NOT NULL;
BEGIN
  PERFORM set_config('sift.enable_scan', 'on', true);
  PERFORM set_config('sift.enable_agg', 'on', true);
  PERFORM set_config('sift.enable_col_scan', 'on', true);
  IF has_scope AND want_mode = 'map' THEN
    PERFORM set_config('sift.agg_scope', 'off', true);
  END IF;
  FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, SUMMARY OFF, TIMING OFF) ' || q LOOP
    IF l ~ 'Custom Scan \(Sift Two-Level Aggregate\)' THEN has_two := true; END IF;
    has_scope_summary := has_scope_summary OR (l LIKE '%Scope Source: Stored summary%');
    stored_agg := stored_agg + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0);
    two_pre := two_pre + coalesce(substring(l from 'Pre-Aggregated Granules:\s*(\d+)')::int, 0);
    gran_scanned := gran_scanned + coalesce(substring(l from 'Granules:\s*(\d+) scanned')::int, 0);
  END LOOP;
  EXECUTE 'CREATE TEMP TABLE _on ON COMMIT DROP AS ' || q;
  IF has_scope AND want_mode = 'map' THEN
    PERFORM set_config('sift.agg_scope', 'on', true);
  END IF;
  PERFORM set_config('sift.enable_scan', 'off', true);
  PERFORM set_config('sift.enable_agg', 'off', true);
  PERFORM set_config('sift.enable_col_scan', 'off', true);
  EXECUTE 'CREATE TEMP TABLE _off ON COMMIT DROP AS ' || q;
  PERFORM set_config('sift.enable_scan', 'on', true);
  PERFORM set_config('sift.enable_agg', 'on', true);
  PERFORM set_config('sift.enable_col_scan', 'on', true);
  SELECT count(*) INTO diff FROM ((TABLE _on EXCEPT ALL TABLE _off) UNION ALL (TABLE _off EXCEPT ALL TABLE _on)) x;
  DROP TABLE _on, _off;
  label := tag;
  parity_ok := (diff = 0);
  IF is_f1 THEN
    plan_ok := true;
  ELSIF want_mode = 'map' THEN
    plan_ok := (((stored_agg > 0) = want_preagg) AND (NOT want_preagg OR gran_scanned = 0))
      OR (NOT has_scope AND want_preagg AND has_scope_summary);
  ELSIF want_mode = 'two' THEN
    plan_ok := has_two AND ((two_pre > 0) = want_preagg);
  ELSE
    plan_ok := (stored_agg = 0 AND two_pre = 0);
  END IF;
  IF NOT parity_ok THEN
    RAISE EXCEPTION '% parity mismatch: diff=%', tag, diff;
  END IF;
  IF NOT plan_ok THEN
    RAISE EXCEPTION '% plan mismatch: mode=% want_preagg=% stored_agg=% two_pre=% has_two=% gran_scanned=%',
      tag, want_mode, want_preagg, stored_agg, two_pre, has_two, gran_scanned;
  END IF;
  RETURN NEXT;
END $$;

CREATE FUNCTION pg_temp.check_10d_err(tag text, q text)
RETURNS TABLE(label text, same_err bool)
LANGUAGE plpgsql AS $$
DECLARE
  s1 text := 'OK';
  s2 text := 'OK';
BEGIN
  BEGIN
    PERFORM set_config('sift.enable_agg', 'on', true);
    EXECUTE q;
  EXCEPTION WHEN OTHERS THEN
    s1 := SQLSTATE;
  END;
  BEGIN
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE q;
  EXCEPTION WHEN OTHERS THEN
    s2 := SQLSTATE;
  END;
  PERFORM set_config('sift.enable_agg', 'on', true);
  label := tag;
  same_err := (s1 = s2);
  IF NOT same_err THEN
    RAISE EXCEPTION '% error parity mismatch: sift=% pg=%', tag, s1, s2;
  END IF;
  RETURN NEXT;
END $$;

-- P1: map_preagg + GROUPING SETS where slot0-derived keys (cat, sub) are in EVERY grouping set
SELECT * FROM pg_temp.check_10d_pr('P1_map_gsets_common_slot0', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
)
SELECT split_part(k, '_', 1) AS cat, nullif(split_part(k, '_', 2), '') AS sub,
       f.entity_id, p.period, grouping(f.entity_id) AS grp_ent,
       round(avg((v #>> '{}')::float8)::numeric, 6) AS avg_v, count(DISTINCT f.id) AS c_all,
       count(DISTINCT f.id) FILTER (WHERE (v #>> '{}')::float8 >= 8.0) AS c_hi,
       count(DISTINCT f.id) FILTER (WHERE (v #>> '{}')::float8 < 6.0) AS c_lo
FROM t10d_facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t10d_group_members WHERE deleted_at IS NULL AND group_id = 10)
  AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31')
    OR (f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30'))
GROUP BY GROUPING SETS (
  (split_part(k, '_', 1), nullif(split_part(k, '_', 2), ''), f.entity_id, p.period),
  (split_part(k, '_', 1), nullif(split_part(k, '_', 2), ''), p.period)
)
$q$, 'map', true);

-- P2a: map_preagg + quarter coarsening over SIFT_PDIM_MONTH (with shifted interval)
SELECT * FROM pg_temp.check_10d_pr('P2a_map_quarter_shifted', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'), interval '0 day')) p(period, rng, iv)
)
SELECT split_part(k, '_', 1) AS cat, nullif(split_part(k, '_', 2), '') AS sub,
       (date_trunc('quarter', f.event_date)::date + p.iv)::date AS qdate, p.period,
       round(avg((v #>> '{}')::float8)::numeric, 6) AS avg_v, count(DISTINCT f.id) AS c_id, count(DISTINCT f.entity_id) AS c_ent
FROM t10d_facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t10d_group_members WHERE deleted_at IS NULL AND group_id = 10)
  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
GROUP BY 1, 2, 3, 4
$q$, 'map', true);

-- P2b: map_preagg + bare year coarsening over SIFT_PDIM_MONTH (SVD_PG_EXPR derive)
SELECT * FROM pg_temp.check_10d_pr('P2b_map_year_bare', $q$
SELECT split_part(k, '_', 1) AS cat, nullif(split_part(k, '_', 2), '') AS sub,
       date_trunc('year', f.event_date)::date AS ydate,
       round(avg((v #>> '{}')::float8)::numeric, 6) AS avg_v, count(DISTINCT f.id) AS c_id, count(DISTINCT f.entity_id) AS c_ent
FROM t10d_facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t10d_group_members WHERE deleted_at IS NULL AND group_id = 10)
  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
GROUP BY 1, 2, 3
$q$, 'map', true);

-- P2c: two_preagg + quarter coarsening over SIFT_PDIM_MONTH
SELECT * FROM pg_temp.check_10d_pr('P2c_two_quarter', $q$
WITH inner_agg AS (
  SELECT f.id, f.entity_id, date_trunc('quarter', f.event_date)::date AS qdate,
         avg(it.score) AS score, count(f.id) AS items_cnt
  FROM t10d_facts f
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
  WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
    AND f.entity_id IN (SELECT entity_id FROM t10d_group_members WHERE deleted_at IS NULL AND group_id = 10)
    AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
  GROUP BY f.id, f.entity_id, date_trunc('quarter', f.event_date)::date
)
SELECT qdate, round(avg(score)::numeric, 6), sum(items_cnt), count(DISTINCT id)
FROM inner_agg
GROUP BY qdate
$q$, 'two', true);

-- P3: two_preagg + jexpr over lookup_dim producing JSONB (SVEC_DATUM) outer key
SELECT * FROM pg_temp.check_10d_pr('P3_two_jexpr_jsonb_datum', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))) p(period, rng)
),
inner_agg AS (
  SELECT f.id, f.entity_id, p.period,
         jsonb_build_object('city', e.city) AS dim,
         avg(it.score) AS score,
         count(f.id) FILTER (WHERE it.pol = 'pos') AS pos_cnt,
         count(f.id) AS items_cnt
  FROM t10d_facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN t10d_entities e ON e.id = f.entity_id
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
  WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
    AND f.entity_id IN (SELECT entity_id FROM t10d_group_members WHERE deleted_at IS NULL AND group_id = 10)
    AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
  GROUP BY f.id, f.entity_id, p.period, jsonb_build_object('city', e.city)
)
SELECT period, dim, round(avg(score)::numeric, 6) AS avg_s, sum(pos_cnt) AS sum_pos, sum(items_cnt) AS sum_it,
       count(DISTINCT id) AS c_id, count(DISTINCT entity_id) AS c_ent,
       count(DISTINCT id) FILTER (WHERE score >= 8.0) AS c_hi
FROM inner_agg
GROUP BY period, dim
$q$, 'two', true);

-- P3b: map_preagg + fact-attr SVD_PG_EXPR derive (jsonb_build_object('eid', f.entity_id))
SELECT * FROM pg_temp.check_10d_pr('P3b_map_attr_derive', $q$
SELECT split_part(k, '_', 1) AS cat, jsonb_build_object('eid', f.entity_id) AS edim,
       round(avg((v #>> '{}')::float8)::numeric, 6), count(DISTINCT f.id)
FROM t10d_facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t10d_group_members WHERE deleted_at IS NULL AND group_id = 10)
  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
GROUP BY 1, 2
$q$, 'map', true);

-- P3c: two_preagg + shifted quarter + direct fact-attr derive (SVD_PG_EXPR)
SELECT * FROM pg_temp.check_10d_pr('P3c_two_shifted_quarter_attr_derive', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'), interval '1 month')) p(period, rng, iv)
),
inner_agg AS (
  SELECT f.id, p.period,
         (date_trunc('quarter', f.event_date)::date + p.iv)::date AS qdate,
         jsonb_build_object('eid', f.entity_id) AS fdim,
         avg(it.score) AS score, count(f.id) AS items_cnt
  FROM t10d_facts f
  JOIN periods p ON f.event_date <@ p.rng
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
  WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
    AND f.entity_id IN (SELECT entity_id FROM t10d_group_members WHERE deleted_at IS NULL AND group_id = 10)
    AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
  GROUP BY f.id, p.period, 3, 4
)
SELECT period, qdate, fdim, round(avg(score)::numeric, 6), sum(items_cnt), count(DISTINCT id)
FROM inner_agg
GROUP BY 1, 2, 3
$q$, 'two', true);

-- P3d: map_preagg + dictionary-coded text attr (seg) inside fact-attr SVD_PG_EXPR derive
CREATE TABLE t10d_facts_seg (
  id int PRIMARY KEY,
  seg text,
  metrics jsonb
) WITH (autovacuum_enabled = false);
INSERT INTO t10d_facts_seg
SELECT g,
       CASE (g % 3) WHEN 0 THEN 'en' WHEN 1 THEN 'es' ELSE 'de' END,
       jsonb_build_object('overall', round((5.0 + (g % 6))::numeric, 1))
FROM generate_series(1, 12000) g;
VACUUM (FREEZE, ANALYZE) t10d_facts_seg;
CREATE INDEX t10d_facts_seg_sift ON t10d_facts_seg USING sift_col (id, seg, metrics)
  WITH (paths = 'metrics.* float8', buckets = 'metrics.*: [6.0, 8.0]', preagg = 'cube(seg)');
ANALYZE t10d_facts_seg;
SELECT * FROM pg_temp.check_10d_pr('P3d_map_text_attr_derive', $q$
SELECT split_part(k, '_', 1) AS cat, jsonb_build_object('seg', f.seg) AS sdim,
       round(avg((v #>> '{}')::float8)::numeric, 6), count(DISTINCT f.id)
FROM t10d_facts_seg f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
GROUP BY 1, 2
$q$, 'map', true);
DROP TABLE t10d_facts_seg;

-- P4: two_preagg + GROUPING SETS + HAVING grouping(...) + disjoint UNION ALL lookup dim
SELECT * FROM pg_temp.check_10d_pr('P4_two_gsets_disjoint_union', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))) p(period, rng)
),
ent_sets AS (
  SELECT id, 'base'::text AS s FROM t10d_entities WHERE id IN (1, 2)
  UNION ALL
  SELECT id, 'comp'::text AS s FROM t10d_entities WHERE id IN (3, 4)
),
inner_agg AS (
  SELECT f.id, f.entity_id, es.s, p.period,
         avg(it.score) AS score,
         count(f.id) FILTER (WHERE it.pol = 'pos') AS pos_cnt,
         count(f.id) AS items_cnt
  FROM t10d_facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN ent_sets es ON es.id = f.entity_id
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
  WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
    AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
  GROUP BY f.id, f.entity_id, es.s, p.period
)
SELECT s, entity_id, period, round(avg(score)::numeric, 6) AS avg_s, sum(pos_cnt) AS sum_pos, count(DISTINCT id) AS c_id,
       count(DISTINCT id) FILTER (WHERE score >= 8.0) AS c_hi
FROM inner_agg
GROUP BY GROUPING SETS ((s, entity_id, period), (s, period), (entity_id, period), (period))
HAVING s != 'all' OR grouping(entity_id) > 0
$q$, 'two', true);

-- P5: map_preagg + SubPlan-bearing jexpr over lookup_dim
SELECT * FROM pg_temp.check_10d_pr('P5_map_subplan_jexpr', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))) p(period, rng)
)
SELECT split_part(k, '_', 1) AS cat, nullif(split_part(k, '_', 2), '') AS sub, p.period,
       CASE WHEN e.cc IN (SELECT code FROM t10d_ref_cc) THEN jsonb_build_object('cc', e.cc) ELSE NULL END AS dim,
       round(avg((v #>> '{}')::float8)::numeric, 6), count(DISTINCT f.id)
FROM t10d_facts f
JOIN periods p ON f.event_date <@ p.rng
JOIN t10d_entities e ON e.id = f.entity_id
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t10d_group_members WHERE deleted_at IS NULL AND group_id = 10)
  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
GROUP BY 1, 2, 3, 4
$q$, 'map', true);

-- P5b: two_preagg + SubPlan-bearing jexpr over lookup_dim
SELECT * FROM pg_temp.check_10d_pr('P5b_two_subplan_jexpr', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))) p(period, rng)
),
inner_agg AS (
  SELECT f.id, f.entity_id, p.period,
         CASE WHEN e.cc IN (SELECT code FROM t10d_ref_cc) THEN jsonb_build_object('cc', e.cc) ELSE NULL END AS dim,
         avg(it.score) AS score,
         count(f.id) AS items_cnt
  FROM t10d_facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN t10d_entities e ON e.id = f.entity_id
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
  WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
    AND f.entity_id IN (SELECT entity_id FROM t10d_group_members WHERE deleted_at IS NULL AND group_id = 10)
    AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
  GROUP BY f.id, f.entity_id, p.period,
           CASE WHEN e.cc IN (SELECT code FROM t10d_ref_cc) THEN jsonb_build_object('cc', e.cc) ELSE NULL END
)
SELECT period, dim, round(avg(score)::numeric, 6), sum(items_cnt), count(DISTINCT id)
FROM inner_agg
GROUP BY period, dim
$q$, 'two', true);

-- N1 (Adversarial): GROUPING SETS drops slot0-derived key -> COUNT(DISTINCT f.id) MUST NOT overcount
SELECT * FROM pg_temp.check_10d_pr('N1_drop_slot0_gset', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]'))) p(period, rng)
)
SELECT split_part(k, '_', 1) AS cat, f.entity_id, p.period,
       count(DISTINCT f.id), round(avg((v #>> '{}')::float8)::numeric, 6)
FROM t10d_facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t10d_group_members WHERE deleted_at IS NULL AND group_id = 10)
  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
GROUP BY GROUPING SETS (
  (split_part(k, '_', 1), f.entity_id, p.period),
  (f.entity_id, p.period)
)
$q$, 'none', false);

-- N2 (Adversarial): overlapping UNION ALL lookup dim (entity_id=1 in BOTH 'base' and 'comp') with GROUPING SETS dropping s
SELECT * FROM pg_temp.check_10d_pr('N2_overlap_union_gset', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))) p(period, rng)
),
ent_sets AS (
  SELECT id, 'base'::text AS s FROM t10d_entities WHERE id IN (1, 2)
  UNION ALL
  SELECT id, 'comp'::text AS s FROM t10d_entities WHERE id IN (1, 3)
),
inner_agg AS (
  SELECT f.id, f.entity_id, es.s, p.period, avg(it.score) AS score
  FROM t10d_facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN ent_sets es ON es.id = f.entity_id
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
  WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
    AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
  GROUP BY f.id, f.entity_id, es.s, p.period
)
SELECT s, entity_id, period, round(avg(score)::numeric, 6), count(DISTINCT id)
FROM inner_agg
GROUP BY GROUPING SETS ((s, entity_id, period), (entity_id, period))
$q$, 'two', false);

-- N3a (Adversarial): non-month-aligned date_trunc('week', ...) falls back cleanly with exact parity
SELECT * FROM pg_temp.check_10d_pr('N3a_week_fallback', $q$
SELECT split_part(k, '_', 1) AS cat, date_trunc('week', f.event_date)::date AS wdate,
       count(DISTINCT f.id), round(avg((v #>> '{}')::float8)::numeric, 6)
FROM t10d_facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t10d_group_members WHERE deleted_at IS NULL AND group_id = 10)
  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
GROUP BY 1, 2
$q$, 'none', false);

-- N3b (Adversarial): non-UTC DST timezone preserves exact PG parity for quarter
SET timezone = 'America/Sao_Paulo';
SELECT * FROM pg_temp.check_10d_pr('N3b_non_utc_quarter', $q$
SELECT split_part(k, '_', 1) AS cat, date_trunc('quarter', f.event_date)::date AS qdate,
       count(DISTINCT f.id) AS c_id, round(avg((v #>> '{}')::float8)::numeric, 6) AS avg_v
FROM t10d_facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t10d_group_members WHERE deleted_at IS NULL AND group_id = 10)
  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
GROUP BY 1, 2
$q$, 'map', true);
SET timezone = 'UTC';

-- N4 (Adversarial): SubPlan-bearing jexpr with raising division branch preserves exact error parity
SELECT * FROM pg_temp.check_10d_err('N4_subplan_raising_parity', $q$
SELECT split_part(k, '_', 1) AS cat,
       CASE WHEN e.cc IN (SELECT code FROM t10d_ref_cc) THEN (1 / (f.src_id - 1))::text ELSE NULL END AS dim,
       count(DISTINCT f.id)
FROM t10d_facts f
JOIN t10d_entities e ON e.id = f.entity_id
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (1, 2, 3)
GROUP BY 1, 2
$q$);

DROP TABLE t10d_facts, t10d_group_members, t10d_ref_cc, t10d_entities;
