-- Track 10F-C + 10D-A: 1- & 2-elem-dim per-fact list cubes + mapped-granule dead-LEFT JOIN bypass in two_preagg
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.enable_agg = on;
SET sift.test_create_format1 = off;

CREATE TABLE t_10f_entities (
  id int PRIMARY KEY,
  etype text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO t_10f_entities VALUES (1, 'h1'), (2, 'h1'), (3, 'h2'), (4, 'h2');

CREATE TABLE t_10f_group_members (
  group_id int NOT NULL,
  entity_id int NOT NULL,
  deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX t_10f_gm_active ON t_10f_group_members (entity_id, group_id) WHERE deleted_at IS NULL;
INSERT INTO t_10f_group_members VALUES (10, 1, NULL), (10, 2, NULL), (10, 3, NULL);

CREATE TABLE t_10f_lmap (
  etype text NOT NULL,
  src_cat text NOT NULL,
  src_sub text NOT NULL,
  mapped_cat text,
  mapped_sub text,
  bad_div int NOT NULL DEFAULT 0,
  bad_txt text NOT NULL DEFAULT 'bad',
  bad_i4 int NOT NULL DEFAULT 2147483647
) WITH (autovacuum_enabled = false);
CREATE INDEX t_10f_lmap_idx ON t_10f_lmap (etype, src_cat, src_sub);
INSERT INTO t_10f_lmap VALUES
  ('h1', 'raw_c1', 'raw_u1', 'mc1', 'mu1'),
  ('h2', 'raw_c1', 'raw_u1', 'mc1', 'mu1');

CREATE TABLE t_10f_facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamp,
  doc jsonb,
  src_id int NOT NULL
) WITH (autovacuum_enabled = false);

-- Entities 1 & 2 (mapped granule 0 + mixed granule 1): mapped = true; Entity 3: unmapped -> falls back to t_lmap
INSERT INTO t_10f_facts
SELECT
  g,
  CASE WHEN g <= 8000 THEN 1 + ((g - 1) % 2) ELSE 3 END,
  DATE '2025-01-01' + ((g * 7) % 360),
  NULL,
  CASE WHEN g <= 8000 THEN
    jsonb_build_object(
      'mapped', true,
      'items', jsonb_build_array(
        jsonb_build_object('cat', 'mc1', 'sub', 'mu1', 'pol', CASE (g % 3) WHEN 0 THEN 'pos' WHEN 1 THEN 'neg' ELSE 'neu' END, 'score', (5.0 + (g % 6))::float8),
        jsonb_build_object('cat', 'mc2', 'sub', 'mu2', 'pol', 'pos', 'score', (6.0 + (g % 5))::float8)
      )
    )
  ELSE
    jsonb_build_object(
      'items', jsonb_build_array(
        jsonb_build_object('cat', 'raw_c1', 'sub', 'raw_u1', 'pol', 'pos', 'score', (7.0 + (g % 4))::float8)
      )
    )
  END,
  1 + (g % 4)
FROM generate_series(1, 12000) g;

VACUUM (FREEZE, ANALYZE) t_10f_entities, t_10f_group_members, t_10f_lmap, t_10f_facts;

CREATE INDEX t_10f_facts_sift ON t_10f_facts USING sift_col
  (id, entity_id, event_date, deleted_at, doc)
WITH (
  key_order = 'entity_id, event_date',
  paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
  buckets = 'doc.items[].score: [6.0, 8.0]',
  scope = 'group_id: entity_id -> t_10f_group_members(entity_id, group_id) using t_10f_gm_active max_multiplicity(3)'
);
ANALYZE t_10f_facts;

CREATE FUNCTION pg_temp.check_10f(tag text, q text, want_two bool, min_preagg int, max_preagg int DEFAULT 999999, check_no_sort bool DEFAULT true, want_lookup bool DEFAULT NULL, lookup_rel text DEFAULT 't_10f_lmap')
RETURNS TABLE(label text, parity_ok bool, plan_ok bool)
LANGUAGE plpgsql AS $$
DECLARE
  l text;
  has_two bool := false;
  has_sort bool := false;
  preagg_n int := 0;
  diff bigint := 0;
  lookup_before bigint;
  lookup_after bigint;
  has_three_arms bool := false;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SELECT seq_scan + coalesce(idx_scan, 0) INTO lookup_before
    FROM pg_stat_xact_user_tables WHERE relid = lookup_rel::regclass;
  FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, SUMMARY OFF, TIMING OFF) ' || q LOOP
    IF l ~ 'Custom Scan \(Sift Two-Level Aggregate\)' THEN has_two := true; END IF;
    IF l ~ 'Input Aggregate Count: 3' THEN has_three_arms := true; END IF;
    IF l ~ 'Sift Sort|GroupAggregate' THEN has_sort := true; END IF;
    preagg_n := preagg_n + coalesce(substring(l from 'Pre-Aggregated Granules:\s*(\d+)')::int, 0);
  END LOOP;
  SELECT seq_scan + coalesce(idx_scan, 0) INTO lookup_after
    FROM pg_stat_xact_user_tables WHERE relid = lookup_rel::regclass;
  IF want_lookup IS NOT NULL AND (NOT has_three_arms OR (lookup_after > lookup_before) IS DISTINCT FROM want_lookup) THEN
    RAISE EXCEPTION '% lookup scan mismatch: scans=%', tag, lookup_after - lookup_before;
  END IF;
  EXECUTE 'CREATE TEMP TABLE _on ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE _off ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = on;
  SELECT count(*) INTO diff FROM ((TABLE _on EXCEPT ALL TABLE _off) UNION ALL (TABLE _off EXCEPT ALL TABLE _on)) x;
  DROP TABLE _on, _off;
  label := tag;
  parity_ok := (diff = 0);
  plan_ok := (has_two = want_two) AND (NOT want_two OR NOT check_no_sort OR NOT has_sort) AND
             preagg_n BETWEEN min_preagg AND max_preagg;
  IF NOT parity_ok THEN
    RAISE EXCEPTION '% parity mismatch: diff=%', tag, diff;
  END IF;
  IF NOT plan_ok THEN
    RAISE EXCEPTION '% plan mismatch: has_two=% has_sort=% preagg_n=% (want_two=% range=[%,%])',
      tag, has_two, has_sort, preagg_n, want_two, min_preagg, max_preagg;
  END IF;
  RETURN NEXT;
END $$;

-- P1: 1-elem-dim & 2-elem-dim per-fact two-level aggregate on mapped rows + unmapped fallback (all 3 arms use two_preagg)
CREATE FUNCTION pg_temp.mapped_10f_query(all_mapped bool)
RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
  q text := $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.doc
  FROM t_10f_facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN t_10f_entities e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND f.entity_id IN (SELECT entity_id FROM t_10f_group_members WHERE deleted_at IS NULL AND group_id = 10)
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31')
      OR (f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30'))
),
mapped_items AS MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.bperiod, mi.cat, mi.sub, mi.pol, mi.score
  FROM base_facts bf
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_sub ELSE rm.mapped_sub END AS sub,
           it.pol, it.score
    FROM LATERAL (
      SELECT cat AS src_cat, sub AS src_sub, pol, score
      FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
      WHERE it.score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT mapped_cat, mapped_sub
      FROM t_10f_lmap
      WHERE mapped_cat IS NOT NULL
        AND t_10f_lmap.etype = bf.etype
        AND t_10f_lmap.src_cat = it.src_cat
        AND t_10f_lmap.src_sub = it.src_sub
        AND NOT jsonb_exists(bf.doc, 'mapped')
      LIMIT 1
    ) rm ON true
  ) mi ON true
  WHERE mi.cat IS NOT NULL
),
arms AS (
  SELECT * FROM (
    SELECT * FROM (
      SELECT id, entity_id, bperiod, cat, sub,
             avg(score) AS score,
             count(id) FILTER (WHERE pol = 'pos') AS pos_cnt,
             count(id) AS items_cnt
      FROM mapped_items
      GROUP BY id, entity_id, bperiod, cat, sub
      UNION ALL
      (SELECT id, entity_id, bperiod, cat, NULL::text AS sub,
              avg(score) AS score,
              count(id) FILTER (WHERE pol = 'pos') AS pos_cnt,
              count(id) AS items_cnt
       FROM mapped_items
       GROUP BY id, entity_id, bperiod, cat)
    ) AS t1
    UNION ALL
    (SELECT bf.id, bf.entity_id, bf.bperiod, NULL::text AS cat, NULL::text AS sub,
            avg(it.score) AS score,
            count(bf.id) FILTER (WHERE it.pol = 'pos') AS pos_cnt,
            count(bf.id) AS items_cnt
     FROM base_facts bf
     JOIN LATERAL (
       SELECT pol, score
       FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
       WHERE it.score IS NOT NULL
     ) it ON true
     GROUP BY bf.id, bf.entity_id, bf.bperiod)
  ) AS t1
)
SELECT coalesce(a.cat, 'overall') AS cat, a.sub, ad.period,
       round(avg(a.score)::numeric, 6) AS avg_s, sum(a.pos_cnt)::int AS pos_cnt, sum(a.items_cnt)::int AS items_cnt,
       coalesce(count(DISTINCT a.id), 0) AS c_id, count(DISTINCT a.entity_id) AS c_ent,
       count(DISTINCT a.id) FILTER (WHERE a.score >= 8.0) AS c_hi,
       count(DISTINCT a.id) FILTER (WHERE a.score < 6.0) AS c_lo
FROM all_dates ad
LEFT JOIN arms a ON ad.period = a.bperiod
GROUP BY a.cat, a.sub, ad.period
ORDER BY 1, 2 NULLS FIRST, 3
$q$;
BEGIN
  IF all_mapped THEN
    q := replace(q, 't_10f_facts', 't_10f_mapped_facts');
    q := replace(q, 'daterange(''2025-07-01'', ''2025-12-31''', 'daterange(''2025-01-01'', ''2025-12-31''');
    q := replace(q, 'daterange(''2025-01-01'', ''2025-06-30''', 'daterange(''2024-01-01'', ''2024-12-31''');
  END IF;
  RETURN q;
END $$;

CREATE FUNCTION pg_temp.check_10f_mapped(tag text, all_mapped bool, min_preagg int, max_preagg int, want_lookup bool)
RETURNS TABLE(label text, parity_ok bool, plan_ok bool)
LANGUAGE sql AS $$
  SELECT * FROM pg_temp.check_10f(tag, pg_temp.mapped_10f_query(all_mapped),
    true, min_preagg, max_preagg, true, want_lookup)
$$;

CREATE FUNCTION pg_temp.check_10f_lookup_error(
  qual text, expected_state text, init_scan text DEFAULT NULL, direct_on bool DEFAULT false
) RETURNS text
LANGUAGE plpgsql
SET enable_mergejoin = off SET enable_nestloop = off SET enable_memoize = off
SET max_parallel_workers_per_gather = 2 SET min_parallel_table_scan_size = 0
SET parallel_setup_cost = 0 SET parallel_tuple_cost = 0 SET sift.enable_agg = off
SET enable_bitmapscan = off SET random_page_cost = 4 SET min_parallel_index_scan_size = 0 AS $$
DECLARE
  enabled text;
  observed_state text;
  plan_json text;
  lookup_plan jsonb;
  q text := format($q$
WITH per_fact AS (
  SELECT f.id, CASE WHEN jsonb_exists(f.doc, 'mapped') THEN i.cat ELSE rm.mapped_cat END AS cat, avg(i.score) AS score
  FROM t_10f_mapped_facts f
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS i(cat text, score float8)
  LEFT JOIN %s ON rm.src_cat = i.cat AND NOT jsonb_exists(f.doc, 'mapped') AND %s
  WHERE i.score IS NOT NULL
  GROUP BY 1, 2
)
SELECT cat, count(DISTINCT id), avg(score) FROM per_fact GROUP BY cat
$q$, CASE WHEN direct_on THEN 't_10f_lmap rm'
          ELSE format('(SELECT src_cat, mapped_cat FROM t_10f_lmap rm WHERE %s) rm', qual) END,
     CASE WHEN direct_on THEN qual ELSE 'true' END);
BEGIN
  IF init_scan = 'Index Scan' THEN
    SET LOCAL random_page_cost = 0;
  END IF;
  FOREACH enabled IN ARRAY ARRAY['off', 'on'] LOOP
    PERFORM set_config('sift.enable_agg', enabled, true);
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO plan_json;
    IF enabled = 'off' AND plan_json !~ '"Node Type": "Hash Join"[^{}]*"Join Type": "Left"' THEN
      RAISE EXCEPTION 'expected a baseline hash left join for %', qual;
    END IF;
    IF enabled = 'on' AND plan_json !~ 'Sift Two-Level Aggregate' THEN
      RAISE EXCEPTION 'expected Sift Two-Level Aggregate for %', qual;
    END IF;
    IF enabled = 'off' AND init_scan IS NOT NULL THEN
      lookup_plan := jsonb_path_query_first(plan_json::jsonb, '$.** ? (@."Alias" == "rm")');
      IF plan_json !~ '"Parent Relationship": "InitPlan"' OR
         lookup_plan->>'Node Type' IS DISTINCT FROM init_scan OR
         coalesce(lookup_plan->>(CASE WHEN init_scan = 'Index Scan' THEN 'Index Cond' ELSE 'Filter' END), '')
           !~ 'InitPlan|[$][0-9]+' THEN
        RAISE EXCEPTION 'sift.enable_agg=%: expected InitPlan and % qual for %, got %',
          enabled, init_scan, qual, lookup_plan;
      END IF;
    END IF;
    BEGIN
      EXECUTE q;
      observed_state := '00000';
    EXCEPTION WHEN data_exception OR cardinality_violation THEN
      observed_state := SQLSTATE;
    END;
    IF observed_state <> expected_state THEN
      RAISE EXCEPTION 'sift.enable_agg=% for %: expected %, got %', enabled, qual, expected_state, observed_state;
    END IF;
  END LOOP;
  RETURN observed_state;
END $$;
CREATE FUNCTION pg_temp.check_10f_initplan_errors()
RETURNS TABLE(seq_division text, cardinality text, index_division text, invalid_cast text, on_division text)
LANGUAGE sql AS $$
  SELECT pg_temp.check_10f_lookup_error(
           'bad_div = (SELECT 1 / bad_div FROM t_10f_lmap LIMIT 1)', '22012', 'Seq Scan'),
         pg_temp.check_10f_lookup_error(
           'bad_div = (SELECT bad_div FROM t_10f_lmap)', '21000', 'Seq Scan'),
         pg_temp.check_10f_lookup_error(
           'etype = (SELECT (1 / bad_div)::text FROM t_10f_lmap LIMIT 1)', '22012', 'Index Scan'),
         pg_temp.check_10f_lookup_error(
           'bad_div = (SELECT bad_txt::int FROM t_10f_lmap LIMIT 1)', '22P02', 'Seq Scan'),
         pg_temp.check_10f_lookup_error(
           'rm.bad_div = (SELECT 1 / bad_div FROM t_10f_lmap LIMIT 1)', '22012', 'Seq Scan', true);
$$;


CREATE TABLE t_10f_mapped_facts (LIKE t_10f_facts, PRIMARY KEY (id)) WITH (autovacuum_enabled = false);
INSERT INTO t_10f_mapped_facts
  SELECT * FROM t_10f_facts WHERE jsonb_exists(doc, 'mapped');
VACUUM (FREEZE, ANALYZE) t_10f_mapped_facts;
CREATE INDEX t_10f_mapped_facts_sift ON t_10f_mapped_facts USING sift_col (id, entity_id, event_date, deleted_at, doc)
WITH (key_order = 'entity_id, event_date',
      paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
      buckets = 'doc.items[].score: [6.0, 8.0]',
      scope = 'group_id: entity_id -> t_10f_group_members(entity_id, group_id) using t_10f_gm_active max_multiplicity(3)');
ANALYZE t_10f_mapped_facts;
\pset format unaligned
SELECT * FROM pg_temp.check_10f_mapped('P1_f2_3arms_all_mapped_pw0', true, 3, 999999, false);
SELECT * FROM pg_temp.check_10f_mapped('P1_f2_3arms_mapped_bypass', false, 3, 999999, true);
SET max_parallel_workers_per_gather = 2;
SELECT * FROM pg_temp.check_10f_mapped('P1_f2_3arms_all_mapped_pw2', true, 3, 999999, false);
SELECT * FROM pg_temp.check_10f_mapped('P1_f2_3arms_mixed_pw2', false, 3, 999999, true);
SET max_parallel_workers_per_gather = 0;
SELECT 'F2' AS format, pg_temp.check_10f_lookup_error('1 / bad_div > 0', '22012') AS division,
       pg_temp.check_10f_lookup_error('bad_txt::int > 0', '22P02') AS cast,
       pg_temp.check_10f_lookup_error('bad_i4 + 1 > 0', '22003') AS overflow;
ALTER TABLE t_10f_lmap SET (parallel_workers = 2);
SELECT 'F2' AS format, * FROM pg_temp.check_10f_initplan_errors();

CREATE FUNCTION pg_temp.probed_10f_state(qual text, enabled bool) RETURNS text
LANGUAGE plpgsql AS $$
BEGIN
  PERFORM set_config('sift.enable_agg', enabled::text, true);
  EXECUTE replace(replace(pg_temp.mapped_10f_query(false),
    'WHERE mapped_cat IS NOT NULL', 'WHERE mapped_cat IS NOT NULL AND ' || qual),
    't_10f_lmap', 't_10f_probe');
  RETURN '00000';
EXCEPTION WHEN division_by_zero THEN
  RETURN SQLSTATE;
END $$;

BEGIN;
CREATE TEMP TABLE t_10f_probe (LIKE t_10f_lmap INCLUDING ALL) ON COMMIT DROP;
INSERT INTO t_10f_probe TABLE t_10f_lmap;
INSERT INTO t_10f_probe (etype, src_cat, src_sub, mapped_cat, mapped_sub)
SELECT 'z', i::text, 'pad', 'pad', 'pad' FROM generate_series(1, 50000) i;
ANALYZE t_10f_probe;
SET LOCAL seq_page_cost = 100;
SET LOCAL sift.agg_force = on;
SET LOCAL enable_memoize = off;
SELECT * FROM pg_temp.check_10f('probed all mapped',
  replace(pg_temp.mapped_10f_query(true), 't_10f_lmap', 't_10f_probe'), true, 3, 999999, true, false, 't_10f_probe');
SELECT label, pg_temp.probed_10f_state(qual, false) AS postgres, pg_temp.probed_10f_state(qual, true) AS sift
FROM (VALUES
  (1, 'lookup qual', '1 / bad_div > 0'),
  (2, 'lookup InitPlan', 'bad_div = (SELECT 1 / bad_div FROM t_10f_lmap LIMIT 1)')
) AS cases(n, label, qual)
ORDER BY n;
ROLLBACK;

DROP INDEX t_10f_mapped_facts_sift;
SET sift.test_create_format1 = on;
CREATE INDEX t_10f_mapped_facts_sift ON t_10f_mapped_facts USING sift_col (id, entity_id, event_date, deleted_at, doc)
WITH (key_order = 'entity_id, event_date',
      paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
      buckets = 'doc.items[].score: [6.0, 8.0]',
      scope = 'group_id: entity_id -> t_10f_group_members(entity_id, group_id) using t_10f_gm_active max_multiplicity(3)');
SELECT 'F1' AS format, pg_temp.check_10f_lookup_error('1 / bad_div > 0', '22012') AS division,
       pg_temp.check_10f_lookup_error('bad_txt::int > 0', '22P02') AS cast,
       pg_temp.check_10f_lookup_error('bad_i4 + 1 > 0', '22003') AS overflow;
SELECT 'F1' AS format, * FROM pg_temp.check_10f_initplan_errors();
ALTER TABLE t_10f_lmap RESET (parallel_workers);
SET sift.test_create_format1 = off;
\pset format aligned
DROP TABLE t_10f_mapped_facts;


-- N1 (Adversarial): doc = '{"mapped": null, "items": [...]}' -> jsonb_exists(doc, 'mapped') is TRUE even though doc->>'mapped' is NULL
CREATE TABLE t_10f_adv_n1 (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamp,
  doc jsonb
) WITH (autovacuum_enabled = false);
INSERT INTO t_10f_adv_n1
SELECT g, 1 + (g % 2), DATE '2025-01-01' + ((g * 7) % 360), NULL,
  jsonb_build_object(
    'mapped', NULL::text,
    'items', jsonb_build_array(jsonb_build_object('cat', 'raw_c1', 'sub', 'raw_u1', 'pol', 'pos', 'score', 7.0::float8))
  )
FROM generate_series(1, 40) g;
VACUUM (FREEZE, ANALYZE) t_10f_adv_n1;
CREATE INDEX t_10f_adv_n1_sift ON t_10f_adv_n1 USING sift_col (id, entity_id, event_date, deleted_at, doc)
  WITH (key_order = 'entity_id, event_date',
        paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
        buckets = 'doc.items[].score: [6.0, 8.0]');
ANALYZE t_10f_adv_n1;

SELECT * FROM pg_temp.check_10f('N1_mapped_json_null', $q$
WITH periods AS (SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]'))) p(period, rng)),
base_facts AS (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.doc
  FROM t_10f_adv_n1 f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN t_10f_entities e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM t_10f_group_members WHERE deleted_at IS NULL AND group_id = 10)
    AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
),
mapped_items AS MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.bperiod, mi.cat, mi.sub, mi.pol, mi.score
  FROM base_facts bf
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_sub ELSE rm.mapped_sub END AS sub,
           it.pol, it.score
    FROM LATERAL (SELECT cat AS src_cat, sub AS src_sub, pol, score FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, pol text, score float8) WHERE it.score IS NOT NULL) it
    LEFT JOIN LATERAL (SELECT mapped_cat, mapped_sub FROM t_10f_lmap WHERE mapped_cat IS NOT NULL AND t_10f_lmap.etype = bf.etype AND t_10f_lmap.src_cat = it.src_cat AND t_10f_lmap.src_sub = it.src_sub AND NOT jsonb_exists(bf.doc, 'mapped') LIMIT 1) rm ON true
  ) mi ON true
  WHERE mi.cat IS NOT NULL
),
arms AS (
  SELECT id, entity_id, bperiod, cat, sub, avg(score) AS score, count(id) FILTER (WHERE pol = 'pos') AS pos_cnt FROM mapped_items GROUP BY 1,2,3,4,5
  UNION ALL
  (SELECT id, entity_id, bperiod, cat, NULL::text, avg(score), count(id) FILTER (WHERE pol = 'pos') FROM mapped_items GROUP BY 1,2,3,4)
  UNION ALL
  (SELECT bf.id, bf.entity_id, bf.bperiod, NULL::text, NULL::text, avg(it.score), count(bf.id) FILTER (WHERE it.pol = 'pos')
   FROM base_facts bf CROSS JOIN LATERAL (SELECT pol, score FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, pol text, score float8) WHERE it.score IS NOT NULL) it GROUP BY 1,2,3)
)
SELECT coalesce(cat, 'overall'), sub, bperiod, round(avg(score)::numeric, 6), sum(pos_cnt)::int, count(DISTINCT id)
FROM arms GROUP BY 1,2,3 ORDER BY 1, 2 NULLS FIRST, 3
$q$, true, 0);

-- N2 (Adversarial): mapped granule with sub IS NULL collides with Arm 2 (cat, NULL) -> MUST reject pair preagg and deduplicate cleanly
CREATE TABLE t_10f_adv_n2 (LIKE t_10f_adv_n1 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO t_10f_adv_n2
SELECT g, 1 + (g % 2), DATE '2025-01-01' + ((g * 7) % 360), NULL,
  jsonb_build_object(
    'mapped', true,
    'items', jsonb_build_array(jsonb_build_object('cat', 'mc1', 'sub', CASE WHEN g % 5 = 0 THEN NULL ELSE 'mu1' END, 'pol', 'pos', 'score', 7.0::float8))
  )
FROM generate_series(1, 40) g;
VACUUM (FREEZE, ANALYZE) t_10f_adv_n2;
CREATE INDEX t_10f_adv_n2_sift ON t_10f_adv_n2 USING sift_col (id, entity_id, event_date, deleted_at, doc)
  WITH (key_order = 'entity_id, event_date',
        paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
        buckets = 'doc.items[].score: [6.0, 8.0]');
ANALYZE t_10f_adv_n2;

SELECT * FROM pg_temp.check_10f('N2_sub_null_pair_fallback', $q$
WITH periods AS (SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]'))) p(period, rng)),
base_facts AS (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.doc
  FROM t_10f_adv_n2 f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN t_10f_entities e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM t_10f_group_members WHERE deleted_at IS NULL AND group_id = 10)
    AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
),
mapped_items AS MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.bperiod, mi.cat, mi.sub, mi.pol, mi.score
  FROM base_facts bf
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_sub ELSE rm.mapped_sub END AS sub,
           it.pol, it.score
    FROM LATERAL (SELECT cat AS src_cat, sub AS src_sub, pol, score FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, pol text, score float8) WHERE it.score IS NOT NULL) it
    LEFT JOIN LATERAL (SELECT mapped_cat, mapped_sub FROM t_10f_lmap WHERE mapped_cat IS NOT NULL AND t_10f_lmap.etype = bf.etype AND t_10f_lmap.src_cat = it.src_cat AND t_10f_lmap.src_sub = it.src_sub AND NOT jsonb_exists(bf.doc, 'mapped') LIMIT 1) rm ON true
  ) mi ON true
  WHERE mi.cat IS NOT NULL
),
arms AS (
  SELECT id, entity_id, bperiod, cat, sub, avg(score) AS score, count(id) FILTER (WHERE pol = 'pos') AS pos_cnt FROM mapped_items GROUP BY 1,2,3,4,5
  UNION ALL
  (SELECT id, entity_id, bperiod, cat, NULL::text, avg(score), count(id) FILTER (WHERE pol = 'pos') FROM mapped_items GROUP BY 1,2,3,4)
  UNION ALL
  (SELECT bf.id, bf.entity_id, bf.bperiod, NULL::text, NULL::text, avg(it.score), count(bf.id) FILTER (WHERE it.pol = 'pos')
   FROM base_facts bf CROSS JOIN LATERAL (SELECT pol, score FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, pol text, score float8) WHERE it.score IS NOT NULL) it GROUP BY 1,2,3)
)
SELECT coalesce(cat, 'overall'), sub, bperiod, round(avg(score)::numeric, 6), sum(pos_cnt)::int, count(DISTINCT id)
FROM arms GROUP BY 1,2,3 ORDER BY 1, 2 NULLS FIRST, 3
$q$, true, 0, 1);

-- N3 (Adversarial): mixed granule (99 mapped rows + 1 unmapped row) -> MUST reject pair preagg and probe t_lmap for the unmapped row
CREATE TABLE t_10f_adv_n3 (LIKE t_10f_adv_n1 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO t_10f_adv_n3
SELECT g, 1 + (g % 2), DATE '2025-01-01' + ((g * 7) % 360), NULL,
  CASE WHEN g = 50 THEN
    jsonb_build_object('items', jsonb_build_array(jsonb_build_object('cat', 'raw_c1', 'sub', 'raw_u1', 'pol', 'pos', 'score', 9.0::float8)))
  ELSE
    jsonb_build_object('mapped', true, 'items', jsonb_build_array(jsonb_build_object('cat', 'mc1', 'sub', 'mu1', 'pol', 'pos', 'score', 7.0::float8)))
  END
FROM generate_series(1, 100) g;
VACUUM (FREEZE, ANALYZE) t_10f_adv_n3;
CREATE INDEX t_10f_adv_n3_sift ON t_10f_adv_n3 USING sift_col (id, entity_id, event_date, deleted_at, doc)
  WITH (key_order = 'entity_id, event_date',
        paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
        buckets = 'doc.items[].score: [6.0, 8.0]');
ANALYZE t_10f_adv_n3;

SELECT * FROM pg_temp.check_10f('N3_mixed_granule_fallback', $q$
WITH periods AS (SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]'))) p(period, rng)),
base_facts AS (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.doc
  FROM t_10f_adv_n3 f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN t_10f_entities e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM t_10f_group_members WHERE deleted_at IS NULL AND group_id = 10)
    AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
),
mapped_items AS MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.bperiod, mi.cat, mi.sub, mi.pol, mi.score
  FROM base_facts bf
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_sub ELSE rm.mapped_sub END AS sub,
           it.pol, it.score
    FROM LATERAL (SELECT cat AS src_cat, sub AS src_sub, pol, score FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, pol text, score float8) WHERE it.score IS NOT NULL) it
    LEFT JOIN LATERAL (SELECT mapped_cat, mapped_sub FROM t_10f_lmap WHERE mapped_cat IS NOT NULL AND t_10f_lmap.etype = bf.etype AND t_10f_lmap.src_cat = it.src_cat AND t_10f_lmap.src_sub = it.src_sub AND NOT jsonb_exists(bf.doc, 'mapped') LIMIT 1) rm ON true
  ) mi ON true
  WHERE mi.cat IS NOT NULL
),
arms AS (
  SELECT id, entity_id, bperiod, cat, sub, avg(score) AS score, count(id) FILTER (WHERE pol = 'pos') AS pos_cnt FROM mapped_items GROUP BY 1,2,3,4,5
  UNION ALL
  (SELECT id, entity_id, bperiod, cat, NULL::text, avg(score), count(id) FILTER (WHERE pol = 'pos') FROM mapped_items GROUP BY 1,2,3,4)
  UNION ALL
  (SELECT bf.id, bf.entity_id, bf.bperiod, NULL::text, NULL::text, avg(it.score), count(bf.id) FILTER (WHERE it.pol = 'pos')
   FROM base_facts bf CROSS JOIN LATERAL (SELECT pol, score FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, pol text, score float8) WHERE it.score IS NOT NULL) it GROUP BY 1,2,3)
)
SELECT coalesce(cat, 'overall'), sub, bperiod, round(avg(score)::numeric, 6), sum(pos_cnt)::int, count(DISTINCT id)
FROM arms GROUP BY 1,2,3 ORDER BY 1, 2 NULLS FIRST, 3
$q$, true, 0, 1);

DROP TABLE t_10f_adv_n1, t_10f_adv_n2, t_10f_adv_n3;

-- Neon 10D-A Finding 1: GROUPING SETS + 1-to-many overlapping lookup dim + spine join COUNT(DISTINCT id) exact PG parity
SELECT * FROM pg_temp.check_10f('D1_gsets_1toN_lookup_spine', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
ent_sets AS (
  SELECT id, 'base'::text AS s FROM t_10f_entities WHERE id IN (1, 2)
  UNION ALL
  SELECT id, 'comp'::text AS s FROM t_10f_entities WHERE id IN (1, 3)
),
inner_agg AS (
  SELECT f.id, f.entity_id, es.s, p.period, avg(it.score) AS score
  FROM t_10f_facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN ent_sets es ON es.id = f.entity_id
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
  WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31')
      OR (f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30'))
  GROUP BY f.id, f.entity_id, es.s, p.period
)
SELECT a.s, ad.period, count(DISTINCT a.id), round(avg(a.score)::numeric, 6)
FROM all_dates ad
LEFT JOIN inner_agg a ON a.period = ad.period
GROUP BY GROUPING SETS ((a.s, ad.period), (ad.period))
ORDER BY 1 NULLS FIRST, 2
$q$, true, 0);

-- Neon 10D-A Finding 2: LATERAL rescan with jexpr + SubPlan (parity + preagg hit across rescans)
SELECT * FROM pg_temp.check_10f('D2_lateral_rescan_jexpr_subplan', $q$
SELECT q.k, r.period, r.dim, r.avg_s, r.c_id
FROM generate_series(1, 20) q(k)
CROSS JOIN LATERAL (
  WITH periods AS (
    SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]'))) p(period, rng)
  ),
  inner_agg AS (
    SELECT f.id, f.entity_id, p.period,
           CASE WHEN e.etype IN (SELECT etype FROM t_10f_entities WHERE etype = 'h1') THEN 'h1_grp' ELSE 'other_grp' END AS dim,
           avg(it.score) AS score
    FROM t_10f_facts f
    JOIN periods p ON f.event_date <@ p.rng
    JOIN t_10f_entities e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
    WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
      AND f.entity_id IN (SELECT entity_id FROM t_10f_group_members WHERE deleted_at IS NULL AND group_id = 10)
      AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
    GROUP BY f.id, f.entity_id, p.period,
             CASE WHEN e.etype IN (SELECT etype FROM t_10f_entities WHERE etype = 'h1') THEN 'h1_grp' ELSE 'other_grp' END
  )
  SELECT period, dim, round(avg(score)::numeric, 6) AS avg_s, count(DISTINCT id) AS c_id
  FROM inner_agg
  GROUP BY period, dim
  HAVING count(DISTINCT id) > (q.k * 0 - 1)
) r
ORDER BY 1, 2, 3
$q$, true, 2, 999999, false);

-- Bounded ExecutorState check over 200 LATERAL rescans with jexpr + SubPlan
SELECT (max(used_b) - min(used_b)) < 65536 AS lateral_rescan_mem_bounded
FROM (
  SELECT q.k,
         (SELECT sum(used_bytes) FROM pg_backend_memory_contexts WHERE name IN ('ExecutorState', 'ExprContext', 'sift expression results')) AS used_b
  FROM generate_series(1, 200) q(k)
  CROSS JOIN LATERAL (
    WITH periods AS (
      SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]'))) p(period, rng)
    ),
    inner_agg AS (
      SELECT f.id, f.entity_id, p.period,
             CASE WHEN e.etype IN (SELECT etype FROM t_10f_entities WHERE etype = 'h1') THEN 'h1_grp' ELSE 'other_grp' END AS dim,
             avg(it.score) AS score
      FROM t_10f_facts f
      JOIN periods p ON f.event_date <@ p.rng
      JOIN t_10f_entities e ON e.id = f.entity_id
      CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
      WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
        AND f.entity_id IN (SELECT entity_id FROM t_10f_group_members WHERE deleted_at IS NULL AND group_id = 10)
        AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
      GROUP BY f.id, f.entity_id, p.period,
               CASE WHEN e.etype IN (SELECT etype FROM t_10f_entities WHERE etype = 'h1') THEN 'h1_grp' ELSE 'other_grp' END
    )
    SELECT period, dim, count(DISTINCT id) AS c_id
    FROM inner_agg
    GROUP BY period, dim
    HAVING count(DISTINCT id) > (q.k * 0 - 1)
  ) r
) t;

-- Format 1 parity check
DROP INDEX t_10f_facts_sift;
CREATE INDEX t_10f_facts_sift ON t_10f_facts USING sift_col (id, entity_id, event_date, deleted_at, doc)
WITH (key_order = 'entity_id, event_date',
      paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
      buckets = 'doc.items[].score: [5.0, 9.0]',
      scope = 'group_id: entity_id -> t_10f_group_members(entity_id, group_id) using t_10f_gm_active max_multiplicity(3)');
\pset format unaligned
SELECT * FROM pg_temp.check_10f_mapped('P1_f2_3arms_no_cube', false, 0, 0, true);
\pset format aligned

DROP INDEX t_10f_facts_sift;
SET sift.test_create_format1 = on;
CREATE INDEX t_10f_facts_sift ON t_10f_facts USING sift_col
  (id, entity_id, event_date, deleted_at, doc)
WITH (
  key_order = 'entity_id, event_date',
  paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
  buckets = 'doc.items[].score: [6.0, 8.0]',
  scope = 'group_id: entity_id -> t_10f_group_members(entity_id, group_id) using t_10f_gm_active max_multiplicity(3)'
);
ANALYZE t_10f_facts;

SELECT * FROM pg_temp.check_10f('P1_f1_parity', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.doc
  FROM t_10f_facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN t_10f_entities e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND f.entity_id IN (SELECT entity_id FROM t_10f_group_members WHERE deleted_at IS NULL AND group_id = 10)
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31')
      OR (f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30'))
),
mapped_items AS MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.bperiod, mi.cat, mi.sub, mi.pol, mi.score
  FROM base_facts bf
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_sub ELSE rm.mapped_sub END AS sub,
           it.pol, it.score
    FROM LATERAL (
      SELECT cat AS src_cat, sub AS src_sub, pol, score
      FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
      WHERE it.score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT mapped_cat, mapped_sub
      FROM t_10f_lmap
      WHERE mapped_cat IS NOT NULL
        AND t_10f_lmap.etype = bf.etype
        AND t_10f_lmap.src_cat = it.src_cat
        AND t_10f_lmap.src_sub = it.src_sub
        AND NOT jsonb_exists(bf.doc, 'mapped')
      LIMIT 1
    ) rm ON true
  ) mi ON true
  WHERE mi.cat IS NOT NULL
),
arms AS (
  SELECT * FROM (
    SELECT * FROM (
      SELECT id, entity_id, bperiod, cat, sub,
             avg(score) AS score,
             count(id) FILTER (WHERE pol = 'pos') AS pos_cnt,
             count(id) AS items_cnt
      FROM mapped_items
      GROUP BY id, entity_id, bperiod, cat, sub
      UNION ALL
      (SELECT id, entity_id, bperiod, cat, NULL::text AS sub,
              avg(score) AS score,
              count(id) FILTER (WHERE pol = 'pos') AS pos_cnt,
              count(id) AS items_cnt
       FROM mapped_items
       GROUP BY id, entity_id, bperiod, cat)
    ) AS t1
    UNION ALL
    (SELECT bf.id, bf.entity_id, bf.bperiod, NULL::text AS cat, NULL::text AS sub,
            avg(it.score) AS score,
            count(bf.id) FILTER (WHERE it.pol = 'pos') AS pos_cnt,
            count(bf.id) AS items_cnt
     FROM base_facts bf
     JOIN LATERAL (
       SELECT pol, score
       FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
       WHERE it.score IS NOT NULL
     ) it ON true
     GROUP BY bf.id, bf.entity_id, bf.bperiod)
  ) AS t1
)
SELECT coalesce(a.cat, 'overall') AS cat, a.sub, ad.period,
       round(avg(a.score)::numeric, 6) AS avg_s, sum(a.pos_cnt)::int AS pos_cnt, sum(a.items_cnt)::int AS items_cnt,
       coalesce(count(DISTINCT a.id), 0) AS c_id, count(DISTINCT a.entity_id) AS c_ent,
       count(DISTINCT a.id) FILTER (WHERE a.score >= 8.0) AS c_hi,
       count(DISTINCT a.id) FILTER (WHERE a.score < 6.0) AS c_lo
FROM all_dates ad
LEFT JOIN arms a ON ad.period = a.bperiod
GROUP BY a.cat, a.sub, ad.period
ORDER BY 1, 2 NULLS FIRST, 3
$q$, true, 0);

SELECT * FROM pg_temp.check_10f('D1_f1_gsets_1toN_lookup_spine', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
ent_sets AS (
  SELECT id, 'base'::text AS s FROM t_10f_entities WHERE id IN (1, 2)
  UNION ALL
  SELECT id, 'comp'::text AS s FROM t_10f_entities WHERE id IN (1, 3)
),
inner_agg AS (
  SELECT f.id, f.entity_id, es.s, p.period, avg(it.score) AS score
  FROM t_10f_facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN ent_sets es ON es.id = f.entity_id
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
  WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31')
      OR (f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30'))
  GROUP BY f.id, f.entity_id, es.s, p.period
)
SELECT a.s, ad.period, count(DISTINCT a.id), round(avg(a.score)::numeric, 6)
FROM all_dates ad
LEFT JOIN inner_agg a ON a.period = ad.period
GROUP BY GROUPING SETS ((a.s, ad.period), (ad.period))
ORDER BY 1 NULLS FIRST, 2
$q$, true, 0);

CREATE FUNCTION pg_temp.check_10f_overall(tag text, min_preagg int, max_preagg int)
RETURNS TABLE(label text, parity_ok bool, plan_ok bool)
LANGUAGE sql AS $$
SELECT * FROM pg_temp.check_10f(tag, $q$
WITH periods AS (
  SELECT * FROM (VALUES ('h1', daterange('2025-01-01', '2025-06-30', '[]')),
                        ('h2', daterange('2025-07-01', '2025-12-31', '[]'))) p(period, rng)
),
per_fact AS (
  SELECT f.id, f.entity_id, f.src_id, p.period, avg(it.score) AS score,
         count(f.id) FILTER (WHERE it.pol = 'pos') AS pos_cnt
  FROM t_10f_facts f
  JOIN periods p ON f.event_date <@ p.rng
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
  WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
    AND f.entity_id IN (SELECT entity_id FROM t_10f_group_members WHERE deleted_at IS NULL AND group_id = 10)
    AND ((f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30')
      OR (f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'))
  GROUP BY f.id, f.entity_id, f.src_id, p.period
)
SELECT p.period, f.src_id, round(avg(f.score)::numeric, 6), sum(f.pos_cnt), count(DISTINCT f.id)
FROM periods p
LEFT JOIN per_fact f ON f.period = p.period
GROUP BY p.period, f.src_id
$q$, true, min_preagg, max_preagg);
$$;

DROP INDEX t_10f_facts_sift;
SET sift.test_create_format1 = off;
CREATE INDEX t_10f_facts_sift ON t_10f_facts USING sift_col (id, entity_id, src_id, event_date, deleted_at, doc)
WITH (key_order = 'entity_id, event_date',
      paths = 'doc.items[]{pol astext, score float8}',
      buckets = 'doc.items[].score: [6.0, 8.0]',
      preagg = 'cube(src_id); rollup(doc.items[].pol: doc.items[].score)');
SELECT * FROM pg_temp.check_10f_overall('P2_f2_overall_src_id', 1, 999999);

DROP INDEX t_10f_facts_sift;
SET sift.test_create_format1 = on;
CREATE INDEX t_10f_facts_sift ON t_10f_facts USING sift_col (id, entity_id, src_id, event_date, deleted_at, doc)
WITH (key_order = 'entity_id, event_date',
      paths = 'doc.items[]{pol astext, score float8}',
      buckets = 'doc.items[].score: [6.0, 8.0]');
SELECT * FROM pg_temp.check_10f_overall('P2_f1_overall_src_id', 0, 0);

-- Two arms share the NULL-sub group in the first two granules. The other four
-- granules use stored counts with an equivalent key in a different representation.
SET sift.test_limits = 'f2_granule_rows=2048';
CREATE TABLE t_10f_key_facts (id int PRIMARY KEY, entity_id int NOT NULL, doc jsonb NOT NULL)
  WITH (autovacuum_enabled = false);
INSERT INTO t_10f_key_facts
SELECT g, CASE WHEN g <= 4096 THEN 1 ELSE 2 END,
       jsonb_build_object('items', jsonb_build_array(jsonb_build_object(
         'cat', 'c' || (g % 5), 'sub', CASE WHEN g <= 4096 THEN NULL ELSE 's' || (g % 3) END, 'score', 7.0)))
FROM generate_series(1, 12288) g;
VACUUM (FREEZE, ANALYZE) t_10f_key_facts;

CREATE FUNCTION pg_temp.check_10f_id_key(tag text, first_key text, next_key text, preagg int)
RETURNS TABLE(label text, parity_ok bool, plan_ok bool)
LANGUAGE sql AS $$
SELECT * FROM pg_temp.check_10f(tag, format($q$
SELECT * FROM (
  WITH items AS (
    SELECT f.id, CASE WHEN f.entity_id = 1 THEN %s ELSE %s END AS k, i.cat, i.sub, i.score
    FROM t_10f_key_facts f
    CROSS JOIN LATERAL (SELECT * FROM jsonb_to_recordset(f.doc -> 'items') AS i(cat text, sub text, score float8)
                        WHERE i.score IS NOT NULL) i
  ), arms AS (
    SELECT id, k, cat, sub, avg(score) AS score FROM items GROUP BY 1, 2, 3, 4
    UNION ALL
    SELECT id, k, cat, NULL::text, avg(score) FROM items GROUP BY 1, 2, 3
  )
  SELECT cat, sub, k, count(DISTINCT id), avg(score)
  FROM arms GROUP BY 1, 2, 3
) grouped WHERE sub IS NULL
$q$, first_key, next_key), true, preagg, preagg);
$$;

SET sift.test_create_format1 = off;
CREATE INDEX t_10f_key_idx ON t_10f_key_facts USING sift_col (id, entity_id, doc)
WITH (key_order = 'entity_id, id', paths = 'doc.items[]{cat astext, sub astext, score float8}',
      buckets = 'doc.items[].score: [6.0, 8.0]');
SELECT * FROM pg_temp.check_10f_id_key('f2_numeric_id_key', $$'1.0000'::numeric$$, $$'1'::numeric$$, 8);
SELECT * FROM pg_temp.check_10f_id_key('f2_float_id_key', $$'+0.0'::float8$$, $$'-0.0'::float8$$, 8);
SELECT * FROM pg_temp.check_10f_id_key('f2_nan_id_key', $$'NaN'::float8$$, $$-'NaN'::float8$$, 8);

DROP INDEX t_10f_key_idx;
SET sift.test_create_format1 = on;
CREATE INDEX t_10f_key_idx ON t_10f_key_facts USING sift_col (id, entity_id, doc)
WITH (key_order = 'entity_id, id', paths = 'doc.items[]{cat astext, sub astext, score float8}',
      buckets = 'doc.items[].score: [6.0, 8.0]');
SELECT * FROM pg_temp.check_10f_id_key('f1_numeric_id_key', $$'1.0000'::numeric$$, $$'1'::numeric$$, 0);
SELECT * FROM pg_temp.check_10f_id_key('f1_float_id_key', $$'+0.0'::float8$$, $$'-0.0'::float8$$, 0);
SELECT * FROM pg_temp.check_10f_id_key('f1_nan_id_key', $$'NaN'::float8$$, $$-'NaN'::float8$$, 0);

DROP TABLE t_10f_key_facts;
RESET sift.test_limits;

-- Even when every fact has a mapped category, the left join must run its volatile lookup qual.
CREATE EXTENSION pg_sift_helpers;
CREATE TABLE volatile_facts (id int PRIMARY KEY, doc jsonb);
INSERT INTO volatile_facts VALUES
  (1, '{"mapped":true,"items":[{"cat":"a","score":6},{"cat":"b","score":9}]}'),
  (2, '{"mapped":true,"items":[{"cat":"a","score":6}]}'),
  (3, '{"mapped":true,"items":[{"cat":"b","score":9}]}');
CREATE TABLE volatile_lookup (src text, cat text);
INSERT INTO volatile_lookup VALUES ('a', 'lookup a'), ('b', 'lookup b');
CREATE TEMP SEQUENCE lookup_visits;
VACUUM (FREEZE, ANALYZE) volatile_facts, volatile_lookup;

CREATE FUNCTION pg_temp.check_volatile_lookup()
RETURNS TABLE (control_eligible bool, volatile_fallback bool, same_rows bool, pg_visits bigint, sift_visits bigint)
LANGUAGE plpgsql SET sift.enable_agg = on SET sift.agg_force = on SET seq_page_cost = 100
SET enable_hashjoin = on SET enable_mergejoin = off SET enable_nestloop = off SET enable_memoize = off AS $$
DECLARE
  control text := $q$
    WITH per_fact AS (
      SELECT f.id, CASE WHEN jsonb_exists(f.doc, 'mapped') THEN i.cat ELSE rm.cat END AS cat,
             avg(i.score) AS score
      FROM volatile_facts f
      CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS i(cat text, score float8)
      LEFT JOIN (SELECT * FROM volatile_lookup WHERE true OFFSET 0) rm
        ON rm.src = i.cat AND NOT jsonb_exists(f.doc, 'mapped')
      WHERE i.score IS NOT NULL GROUP BY 1, 2
    )
    SELECT cat, count(DISTINCT id), avg(score) FROM per_fact GROUP BY cat
  $q$;
  q text := replace(control, 'WHERE true', $q$WHERE nextval('lookup_visits') > 0$q$);
  pg_rows text;
BEGIN
  control_eligible := sift_helpers.plan_text(control) LIKE '%Sift Two-Level Aggregate%';
  volatile_fallback := sift_helpers.plan_text(q) NOT LIKE '%Sift Two-Level Aggregate%';
  PERFORM setval('lookup_visits', 1, false);
  pg_rows := sift_helpers.answer(q, false);
  SELECT CASE WHEN is_called THEN last_value ELSE 0 END INTO pg_visits FROM lookup_visits;
  PERFORM setval('lookup_visits', 1, false);
  same_rows := sift_helpers.answer(q, true) = pg_rows;
  SELECT CASE WHEN is_called THEN last_value ELSE 0 END INTO sift_visits FROM lookup_visits;
  RETURN NEXT;
END $$;

\pset format unaligned
SELECT format($q$
  SET sift.test_create_format1 = %s;
  CREATE INDEX volatile_facts_col ON volatile_facts USING sift_col (id, doc)
    WITH (paths = 'doc.mapped astext, doc.items[]{cat astext, score float8}', buckets = 'doc.items[].score: [6.0, 8.0]');
  SELECT * FROM pg_temp.check_volatile_lookup();
  DROP INDEX volatile_facts_col;
$q$, mode) FROM (VALUES ('off'), ('on')) f(mode) \gexec
DROP TABLE volatile_facts, volatile_lookup;
DROP SEQUENCE lookup_visits;
\pset format aligned
DROP EXTENSION pg_sift_helpers;

DROP TABLE t_10f_facts, t_10f_lmap, t_10f_group_members, t_10f_entities;
DROP EXTENSION pg_sift_test;
RESET sift.enable_agg;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET jit;
