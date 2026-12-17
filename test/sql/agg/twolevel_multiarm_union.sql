-- Track 10D-C: Multi-arm Sift Two-Level Aggregate over nested UNION ALL / LEFT JOIN arms + per-arm disjoint two_preagg
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.enable_agg = on;
SET sift.test_create_format1 = off;

CREATE TABLE t_entities (
  id int PRIMARY KEY,
  etype text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO t_entities VALUES (1, 'h1'), (2, 'h1'), (3, 'h2'), (4, 'h2');

CREATE TABLE t_group_members (
  group_id int NOT NULL,
  entity_id int NOT NULL,
  deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX t_gm_active ON t_group_members (entity_id, group_id) WHERE deleted_at IS NULL;
INSERT INTO t_group_members VALUES (10, 1, NULL), (10, 2, NULL), (10, 3, NULL), (10, 4, NULL), (20, 4, NULL);

CREATE TABLE t_lmap (
  etype text NOT NULL,
  src_cat text NOT NULL,
  src_sub text NOT NULL,
  mapped_cat text,
  mapped_sub text
) WITH (autovacuum_enabled = false);
CREATE INDEX t_lmap_idx ON t_lmap (etype, src_cat, src_sub);
INSERT INTO t_lmap VALUES
  ('h1', 'c1', 'u1', 'mc1', 'mu1'),
  ('h1', 'c2', 'u2', 'mc2', 'mu2'),
  ('h2', 'c1', 'u1', 'mc1', 'mu1'),
  ('h2', 'c2', 'u2', 'mc2', NULL);

CREATE TABLE t_facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamp,
  doc jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO t_facts
SELECT
  g,
  1 + ((g - 1) % 4),
  DATE '2025-01-01' + ((g * 7) % 360),
  NULL,
  jsonb_build_object(
    'items', jsonb_build_array(
      jsonb_build_object('cat', 'c1', 'sub', 'u1', 'pol', CASE (g % 3) WHEN 0 THEN 'pos' WHEN 1 THEN 'neg' ELSE 'neu' END, 'score', (5.0 + (g % 6))::float8),
      jsonb_build_object('cat', 'c2', 'sub', 'u2', 'pol', 'pos', 'score', (6.0 + (g % 5))::float8)
    )
  )
FROM generate_series(1, 4000) g;

VACUUM (FREEZE, ANALYZE) t_entities, t_group_members, t_lmap, t_facts;

CREATE INDEX t_facts_sift ON t_facts USING sift_col
  (id, entity_id, event_date, deleted_at, doc)
WITH (
  key_order = 'entity_id, event_date',
  paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
  buckets = 'doc.items[].score: [6.0, 8.0]',
  scope = 'group_id: entity_id -> t_group_members(entity_id, group_id) using t_gm_active max_multiplicity(3)'
);
ANALYZE t_facts;

CREATE FUNCTION pg_temp.check_10d(tag text, q text, want_two bool, want_preagg bool, want_rows int DEFAULT -1)
RETURNS TABLE(label text, parity_ok bool, plan_ok bool)
LANGUAGE plpgsql AS $$
DECLARE
  l text;
  has_two bool := false;
  has_sort bool := false;
  preagg_n int := 0;
  diff bigint := 0;
  got_rows int := 0;
BEGIN
  SET LOCAL sift.enable_agg = on;
  FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, SUMMARY OFF, TIMING OFF) ' || q LOOP
    IF l ~ 'Custom Scan \(Sift Two-Level Aggregate\)' THEN has_two := true; END IF;
    IF l ~ 'Sift Sort|GroupAggregate' THEN has_sort := true; END IF;
    preagg_n := preagg_n + coalesce(substring(l from 'Pre-Aggregated Granules:\s*(\d+)')::int, 0);
  END LOOP;
  EXECUTE 'CREATE TEMP TABLE _on ON COMMIT DROP AS ' || q;
  GET DIAGNOSTICS got_rows = ROW_COUNT;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE _off ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = on;
  SELECT count(*) INTO diff FROM ((TABLE _on EXCEPT ALL TABLE _off) UNION ALL (TABLE _off EXCEPT ALL TABLE _on)) x;
  DROP TABLE _on, _off;
  label := tag;
  parity_ok := (diff = 0) AND (want_rows < 0 OR got_rows = want_rows);
  plan_ok := (has_two = want_two) AND (NOT want_two OR NOT has_sort) AND ((preagg_n > 0) = want_preagg);
  IF NOT parity_ok THEN
    RAISE EXCEPTION '% parity mismatch: diff=% got_rows=% want_rows=%', tag, diff, got_rows, want_rows;
  END IF;
  IF NOT plan_ok THEN
    RAISE EXCEPTION '% plan mismatch: has_two=% has_sort=% preagg_n=% (want_two=% want_preagg=%)',
      tag, has_two, has_sort, preagg_n, want_two, want_preagg;
  END IF;
  RETURN NEXT;
END $$;

CREATE FUNCTION pg_temp.check_10d_err(tag text, q text, want_state text)
RETURNS TABLE(label text, parity_ok bool, plan_ok bool)
LANGUAGE plpgsql AS $$
DECLARE
  l text;
  has_two bool := false;
  pg_state text := 'OK';
  sift_state text := 'OK';
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.agg_force = on;
  FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    IF l ~ 'Custom Scan \(Sift Two-Level Aggregate\)' THEN has_two := true; END IF;
  END LOOP;
  BEGIN
    SET LOCAL sift.agg_force = off;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE _err_pg ON COMMIT DROP AS ' || q;
  EXCEPTION WHEN OTHERS THEN
    pg_state := SQLSTATE;
  END;
  BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.agg_force = on;
    EXECUTE 'CREATE TEMP TABLE _err_sift ON COMMIT DROP AS ' || q;
  EXCEPTION WHEN OTHERS THEN
    sift_state := SQLSTATE;
  END;
  SET LOCAL sift.agg_force = off;
  label := tag;
  parity_ok := (pg_state = want_state AND sift_state = want_state);
  plan_ok := has_two;
  IF NOT parity_ok OR NOT plan_ok THEN
    RAISE EXCEPTION '% err mismatch: pg=% sift=% want=% has_two=%', tag, pg_state, sift_state, want_state, has_two;
  END IF;
  RETURN NEXT;
END $$;

-- P1 + N1: nested 3-arm UNION ALL, LATERAL LIMIT 1 t_lmap on Arms 1&2, Arm 3 overall, entity 4 mapped_sub IS NULL
SELECT * FROM pg_temp.check_10d('P1_nested_lateral_preagg', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.doc
  FROM t_facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN t_entities e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND f.entity_id IN (SELECT entity_id FROM t_group_members WHERE deleted_at IS NULL AND group_id = 10)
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
      FROM t_lmap
      WHERE mapped_cat IS NOT NULL
        AND t_lmap.etype = bf.etype
        AND t_lmap.src_cat = it.src_cat
        AND t_lmap.src_sub = it.src_sub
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
       round(avg(a.score)::numeric, 6) AS avg_score, sum(a.pos_cnt)::int AS pos_cnt, sum(a.items_cnt)::int AS items_cnt,
       coalesce(count(DISTINCT a.id), 0) AS fact_cnt, count(DISTINCT a.entity_id) AS entity_cnt,
       count(DISTINCT a.id) FILTER (WHERE a.score >= 8.0) AS hi_cnt,
       count(DISTINCT a.id) FILTER (WHERE a.score < 6.0) AS lo_cnt
FROM all_dates ad
LEFT JOIN arms a ON ad.period = a.bperiod
GROUP BY a.cat, a.sub, ad.period
ORDER BY 1, 2 NULLS FIRST, 3
$q$, true, true);

-- P2: Non-lateral plain LEFT JOIN in Arms 1 & 2 (Part 1b)
SELECT * FROM pg_temp.check_10d('P2_nonlateral_left_join', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.doc
  FROM t_facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN t_entities e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND f.entity_id IN (SELECT entity_id FROM t_group_members WHERE deleted_at IS NULL AND group_id = 10)
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31')
      OR (f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30'))
),
mapped_items AS MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.bperiod,
         CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
         CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_sub ELSE rm.mapped_sub END AS sub,
         it.pol, it.score
  FROM base_facts bf
  CROSS JOIN LATERAL (
    SELECT cat AS src_cat, sub AS src_sub, pol, score
    FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
    WHERE it.score IS NOT NULL
  ) it
  LEFT JOIN t_lmap rm ON rm.etype = bf.etype
    AND rm.src_cat = it.src_cat
    AND rm.src_sub = it.src_sub
    AND rm.mapped_cat IS NOT NULL
    AND NOT jsonb_exists(bf.doc, 'mapped')
  WHERE (CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END) IS NOT NULL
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
     CROSS JOIN LATERAL (
       SELECT pol, score
       FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
       WHERE it.score IS NOT NULL
     ) it
     GROUP BY bf.id, bf.entity_id, bf.bperiod)
  ) AS t1
)
SELECT coalesce(a.cat, 'overall') AS cat, a.sub, ad.period,
       round(avg(a.score)::numeric, 6) AS avg_score, sum(a.pos_cnt)::int AS pos_cnt, sum(a.items_cnt)::int AS items_cnt,
       coalesce(count(DISTINCT a.id), 0) AS fact_cnt, count(DISTINCT a.entity_id) AS entity_cnt
FROM all_dates ad
LEFT JOIN arms a ON ad.period = a.bperiod
GROUP BY a.cat, a.sub, ad.period
ORDER BY 1, 2 NULLS FIRST, 3
$q$, true, true);

-- P3: Distinct non-null constant discriminator (Case 2) + sorted GROUP BY
SELECT * FROM pg_temp.check_10d('P3_const_tag_case2_sorted', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]')),
                        ('empty', daterange('2024-01-01', '2024-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS (
  SELECT f.id, f.entity_id, p.period AS bperiod, f.doc
  FROM t_facts f
  JOIN periods p ON f.event_date <@ p.rng
  WHERE f.deleted_at IS NULL
    AND f.entity_id IN (SELECT entity_id FROM t_group_members WHERE deleted_at IS NULL AND group_id = 10)
    AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31')
      OR (f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30'))
),
arms AS (
  SELECT * FROM (
    SELECT * FROM (
      SELECT bf.id, bf.entity_id, bf.bperiod, 'arm1'::text COLLATE "C" AS tag,
             avg(it.score) AS score, count(bf.id) AS items_cnt
      FROM base_facts bf
      CROSS JOIN LATERAL (
        SELECT score FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, score float8)
        WHERE it.cat = 'c1' AND it.score IS NOT NULL
      ) it
      GROUP BY bf.id, bf.entity_id, bf.bperiod
      UNION ALL
      (SELECT bf.id, bf.entity_id, bf.bperiod, 'arm2'::text COLLATE "C" AS tag,
              avg(it.score) AS score, count(bf.id) AS items_cnt
       FROM base_facts bf
       CROSS JOIN LATERAL (
         SELECT score FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, score float8)
         WHERE it.cat = 'c2' AND it.score IS NOT NULL
       ) it
       GROUP BY bf.id, bf.entity_id, bf.bperiod)
    ) t1
    UNION ALL
    (SELECT bf.id, bf.entity_id, bf.bperiod, NULL::text COLLATE "C" AS tag,
            avg(it.score) AS score, count(bf.id) AS items_cnt
     FROM base_facts bf
     CROSS JOIN LATERAL (
       SELECT score FROM jsonb_to_recordset(bf.doc -> 'items') AS it(score float8)
       WHERE it.score IS NOT NULL
     ) it
     GROUP BY bf.id, bf.entity_id, bf.bperiod)
  ) t2
)
SELECT a.tag, ad.period, round(avg(a.score)::numeric, 6), sum(a.items_cnt)::int, count(DISTINCT a.id)
FROM all_dates ad
LEFT JOIN arms a ON ad.period = a.bperiod
GROUP BY a.tag, ad.period
ORDER BY a.tag NULLS FIRST, ad.period
$q$, true, true);

-- N2 (Adversarial): Arm 3 emits 'mc1'::text (not disjoint from Arms 1 & 2) -> Pre-Aggregated Granules = 0
SELECT * FROM pg_temp.check_10d('N2_non_disjoint_arm3', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.doc
  FROM t_facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN t_entities e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND f.entity_id IN (SELECT entity_id FROM t_group_members WHERE deleted_at IS NULL AND group_id = 10)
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
      FROM t_lmap
      WHERE mapped_cat IS NOT NULL
        AND t_lmap.etype = bf.etype
        AND t_lmap.src_cat = it.src_cat
        AND t_lmap.src_sub = it.src_sub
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
             avg(score) AS score, count(id) AS items_cnt
      FROM mapped_items
      GROUP BY id, entity_id, bperiod, cat, sub
      UNION ALL
      (SELECT id, entity_id, bperiod, cat, NULL::text AS sub,
              avg(score) AS score, count(id) AS items_cnt
       FROM mapped_items
       GROUP BY id, entity_id, bperiod, cat)
    ) AS t1
    UNION ALL
    (SELECT bf.id, bf.entity_id, bf.bperiod, 'mc1'::text AS cat, NULL::text AS sub,
            avg(it.score) AS score, count(bf.id) AS items_cnt
     FROM base_facts bf
     JOIN LATERAL (
       SELECT score
       FROM jsonb_to_recordset(bf.doc -> 'items') AS it(score float8)
       WHERE it.score IS NOT NULL
     ) it ON true
     GROUP BY bf.id, bf.entity_id, bf.bperiod)
  ) AS t1
)
SELECT a.cat, a.sub, ad.period,
       round(avg(a.score)::numeric, 6) AS avg_score, sum(a.items_cnt)::int AS items_cnt,
       count(DISTINCT a.id) AS fact_cnt, count(DISTINCT a.entity_id) AS entity_cnt
FROM all_dates ad
LEFT JOIN arms a ON ad.period = a.bperiod
GROUP BY a.cat, a.sub, ad.period
ORDER BY 1, 2 NULLS FIRST, 3
$q$, true, false);

-- N3 (Adversarial): Empty spine period 'empty' emitted ONCE + preagg + exact PG parity
SELECT * FROM pg_temp.check_10d('N3_empty_spine_period', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]')),
                        ('empty', daterange('2024-01-01', '2024-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.doc
  FROM t_facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN t_entities e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND f.entity_id IN (SELECT entity_id FROM t_group_members WHERE deleted_at IS NULL AND group_id = 10)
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
      FROM t_lmap
      WHERE mapped_cat IS NOT NULL
        AND t_lmap.etype = bf.etype
        AND t_lmap.src_cat = it.src_cat
        AND t_lmap.src_sub = it.src_sub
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
       round(avg(a.score)::numeric, 6) AS avg_score, sum(a.pos_cnt)::int AS pos_cnt, sum(a.items_cnt)::int AS items_cnt,
       coalesce(count(DISTINCT a.id), 0) AS fact_cnt, count(DISTINCT a.entity_id) AS entity_cnt
FROM all_dates ad
LEFT JOIN arms a ON ad.period = a.bperiod
GROUP BY a.cat, a.sub, ad.period
ORDER BY 1, 2 NULLS FIRST, 3
$q$, true, true);

-- Rescan: Nested Loop driving multi-arm two-level aggregate across 3 iterations
CREATE FUNCTION pg_temp.outer_rows(n int) RETURNS SETOF int LANGUAGE sql ROWS 1 COST 100000 AS $$ SELECT generate_series(1, n) $$;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SET enable_memoize = off;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_material = off;

SELECT * FROM pg_temp.check_10d('P4_nested_loop_rescan', $q$
SELECT o.x, r.cat, r.sub, r.period, r.avg_score, r.items_cnt, r.fact_cnt
FROM pg_temp.outer_rows(3) AS o(x)
CROSS JOIN (
  WITH periods AS NOT MATERIALIZED (
    SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                          ('empty', daterange('2024-01-01', '2024-06-30', '[]'))) p(period, rng)
  ),
  all_dates AS NOT MATERIALIZED (SELECT period FROM periods),
  base_facts AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.doc
    FROM t_facts f
    JOIN periods p ON f.event_date <@ p.rng
    JOIN t_entities e ON e.id = f.entity_id
    WHERE f.deleted_at IS NULL
      AND f.entity_id IN (SELECT entity_id FROM t_group_members WHERE deleted_at IS NULL AND group_id = 10)
      AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
  ),
  mapped_items AS NOT MATERIALIZED (
    SELECT bf.id, bf.entity_id, bf.bperiod, mi.cat, mi.sub, mi.score
    FROM base_facts bf
    JOIN LATERAL (
      SELECT CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
             CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_sub ELSE rm.mapped_sub END AS sub,
             it.score
      FROM LATERAL (
        SELECT cat AS src_cat, sub AS src_sub, score
        FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, score float8)
        WHERE it.score IS NOT NULL
      ) it
      LEFT JOIN LATERAL (
        SELECT mapped_cat, mapped_sub
        FROM t_lmap
        WHERE mapped_cat IS NOT NULL
          AND t_lmap.etype = bf.etype
          AND t_lmap.src_cat = it.src_cat
          AND t_lmap.src_sub = it.src_sub
          AND NOT jsonb_exists(bf.doc, 'mapped')
        LIMIT 1
      ) rm ON true
    ) mi ON true
    WHERE mi.cat IS NOT NULL
  ),
  arms AS (
    SELECT * FROM (
      SELECT * FROM (
        SELECT id, entity_id, bperiod, cat, sub, avg(score) AS score, count(id) AS items_cnt
        FROM mapped_items GROUP BY id, entity_id, bperiod, cat, sub
        UNION ALL
        (SELECT id, entity_id, bperiod, cat, NULL::text AS sub, avg(score) AS score, count(id) AS items_cnt
         FROM mapped_items GROUP BY id, entity_id, bperiod, cat)
      ) AS t1
      UNION ALL
      (SELECT bf.id, bf.entity_id, bf.bperiod, NULL::text AS cat, NULL::text AS sub,
              avg(it.score) AS score, count(bf.id) AS items_cnt
       FROM base_facts bf
       JOIN LATERAL (
         SELECT score FROM jsonb_to_recordset(bf.doc -> 'items') AS it(score float8) WHERE it.score IS NOT NULL
       ) it ON true
       GROUP BY bf.id, bf.entity_id, bf.bperiod)
    ) AS t1
  )
  SELECT coalesce(a.cat, 'overall') AS cat, a.sub, ad.period,
         round(avg(a.score)::numeric, 6) AS avg_score, sum(a.items_cnt)::int AS items_cnt,
         coalesce(count(DISTINCT a.id), 0) AS fact_cnt
  FROM all_dates ad
  LEFT JOIN arms a ON ad.period = a.bperiod
  GROUP BY a.cat, a.sub, ad.period
) r
ORDER BY 1, 2, 3 NULLS FIRST, 4
$q$, true, true);

RESET enable_material;
RESET enable_mergejoin;
RESET enable_hashjoin;
RESET enable_memoize;
RESET random_page_cost;
RESET seq_page_cost;

-- F2 sift_table mirror for 4-flavor / F2 regression checks (Neon 10D-C fixes)
CREATE TABLE t_facts_tbl (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamp,
  doc jsonb
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_paths('t_facts_tbl', 'doc', 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}');
INSERT INTO t_facts_tbl SELECT * FROM t_facts;
DO $$ BEGIN PERFORM sift.table_maintain('t_facts_tbl'); END $$;
ANALYZE t_facts_tbl;

CREATE FUNCTION pg_temp.q_spine_left(tbl text, gb text) RETURNS text LANGUAGE sql AS $$
SELECT format($f$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('empty', daterange('2024-01-01', '2024-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS (
  SELECT f.id, p.period AS bperiod, f.doc
  FROM %I f
  JOIN periods p ON f.event_date <@ p.rng
  WHERE f.deleted_at IS NULL
    AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
),
arms AS (
  SELECT bf.id, bf.bperiod, it.cat, avg(it.score) AS score, count(bf.id) AS items_cnt
  FROM base_facts bf
  CROSS JOIN LATERAL (
    SELECT cat, score FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, score float8)
    WHERE it.cat IS NOT NULL AND it.score IS NOT NULL
  ) it
  GROUP BY bf.id, bf.bperiod, it.cat
  UNION ALL
  (SELECT bf.id, bf.bperiod, NULL::text AS cat, avg(it.score) AS score, count(bf.id) AS items_cnt
   FROM base_facts bf
   CROSS JOIN LATERAL (
     SELECT score FROM jsonb_to_recordset(bf.doc -> 'items') AS it(score float8)
     WHERE it.score IS NOT NULL
   ) it
   GROUP BY bf.id, bf.bperiod)
)
SELECT a.cat, %s round(avg(a.score)::numeric, 6) AS avg_score,
       sum(a.items_cnt)::int AS items_cnt, count(DISTINCT a.id) AS fact_cnt, count(*) AS row_cnt
FROM all_dates ad
LEFT JOIN arms a ON ad.period = a.bperiod
GROUP BY %s
ORDER BY 1 NULLS FIRST %s
$f$, tbl,
    CASE WHEN gb ~ 'ad\.period' THEN 'ad.period,' ELSE '' END,
    gb,
    CASE WHEN gb ~ 'ad\.period' THEN ', 2 NULLS FIRST' ELSE '' END)
$$;

CREATE FUNCTION pg_temp.q_err_order(tbl text, denom_offset int) RETURNS text LANGUAGE sql AS $$
SELECT format($f$
WITH base_facts AS NOT MATERIALIZED (
  SELECT f.id, f.doc
  FROM %I f
  WHERE f.deleted_at IS NULL
    AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
),
arms AS (
  SELECT bf.id, 'arm0'::text COLLATE "C" AS tag,
         1.0::float8 / (count(bf.id) + %s) AS score
  FROM base_facts bf
  CROSS JOIN LATERAL (
    SELECT cat FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, pol text)
    WHERE it.cat = 'c1' AND it.pol IS NOT NULL
  ) it
  GROUP BY bf.id
  UNION ALL
  (SELECT bf.id, NULL::text COLLATE "C" AS tag,
          avg(it.score) AS score
   FROM base_facts bf
   CROSS JOIN LATERAL (
     SELECT score FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, score float8)
     WHERE it.cat = 'c2' AND it.score IS NOT NULL
   ) it
   GROUP BY bf.id)
)
SELECT a.tag, avg(a.score)
FROM arms a
GROUP BY a.tag
ORDER BY 1
$f$, tbl, denom_offset)
$$;

-- R1: TWO_DIM_SPINE_LEFT + NULL-tag arm + GROUP BY a.cat -> 3 rows, NO duplicate NULL group (F2 sift_col & sift_table)
SELECT * FROM pg_temp.check_10d('R1_col_spine_left_null_arm_gb_cat', pg_temp.q_spine_left('t_facts', 'a.cat'), true, false, 3);
SELECT * FROM pg_temp.check_10d('R1_tbl_spine_left_null_arm_gb_cat', pg_temp.q_spine_left('t_facts_tbl', 'a.cat'), true, false, 3);

-- R2: TWO_DIM_SPINE_LEFT + NULL-tag arm + GROUPING SETS ((a.cat, ad.period), (a.cat)) -> NO duplicate NULL group
SELECT * FROM pg_temp.check_10d('R2_col_spine_left_null_arm_gsets', pg_temp.q_spine_left('t_facts', 'GROUPING SETS ((a.cat, ad.period), (a.cat))'), true, false);
SELECT * FROM pg_temp.check_10d('R2_tbl_spine_left_null_arm_gsets', pg_temp.q_spine_left('t_facts_tbl', 'GROUPING SETS ((a.cat, ad.period), (a.cat))'), true, false);

-- R3: Control: GROUP BY ad.period, a.cat STILL uses per-arm disjoint preagg (Pre-Aggregated Granules > 0)
SELECT * FROM pg_temp.check_10d('R3_col_spine_left_null_arm_gb_period_cat_ctrl', pg_temp.q_spine_left('t_facts', 'ad.period, a.cat'), true, true);
SELECT * FROM pg_temp.check_10d('R3_tbl_spine_left_null_arm_gb_period_cat_ctrl', pg_temp.q_spine_left('t_facts_tbl', 'ad.period, a.cat'), true, false);

-- R4 + R5: Non-eligible Arm 0 (22012) before eligible Arm 1 (22P02), plus mid-arm error leakcheck
SET sift.agg_force = on;
SELECT * FROM pg_temp.check_10d('R4_col_preagg_ctrl', pg_temp.q_err_order('t_facts', 1), true, true);
RESET sift.agg_force;
INSERT INTO t_facts VALUES (4001, 1, DATE '2025-08-01', NULL, '{"items":[{"cat":"c2","score":"not_a_float"}]}'::jsonb);
INSERT INTO t_facts_tbl VALUES (4001, 1, DATE '2025-08-01', NULL, '{"items":[{"cat":"c2","score":"not_a_float"}]}'::jsonb);
DO $$ BEGIN PERFORM sift.table_maintain('t_facts_tbl'); END $$;
SELECT * FROM pg_temp.check_10d_err('R4_col_arm_error_order', pg_temp.q_err_order('t_facts', -1), '22012');
SELECT * FROM pg_temp.check_10d_err('R4_tbl_arm_error_order', pg_temp.q_err_order('t_facts_tbl', -1), '22012');

DO $$
DECLARE
  tbl text;
  i int;
  got_state text;
BEGIN
  FOREACH tbl IN ARRAY ARRAY['t_facts', 't_facts_tbl'] LOOP
    FOR i IN 1..5 LOOP
      BEGIN
        EXECUTE format($q$
          WITH periods AS (
            SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                                  ('empty', daterange('2024-01-01', '2024-06-30', '[]'))) p(period, rng)
          ),
          all_dates AS (SELECT period FROM periods),
          base_facts AS NOT MATERIALIZED (
            SELECT f.id, p.period AS bperiod, f.doc
            FROM %I f JOIN periods p ON f.event_date <@ p.rng
            WHERE f.deleted_at IS NULL AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
          ),
          arms AS (
            SELECT bf.id, bf.bperiod, 'arm_ok'::text COLLATE "C" AS tag, avg(it.score) AS score
            FROM base_facts bf
            CROSS JOIN LATERAL (
              SELECT score FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, score float8)
              WHERE it.cat = 'c1' AND it.score IS NOT NULL
            ) it
            GROUP BY bf.id, bf.bperiod
            UNION ALL
            (SELECT bf.id, bf.bperiod, 'arm_err'::text COLLATE "C" AS tag, avg(it.score) AS score
             FROM base_facts bf
             CROSS JOIN LATERAL (
               SELECT score FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, score float8)
               WHERE it.cat = 'c2' AND it.score IS NOT NULL
             ) it
             GROUP BY bf.id, bf.bperiod)
          )
          SELECT count(s) FROM (
            SELECT a.tag, ad.period, sum(a.score) AS s
            FROM all_dates ad LEFT JOIN arms a ON ad.period = a.bperiod
            GROUP BY a.tag, ad.period
          ) _s
        $q$, tbl);
        RAISE EXCEPTION 'R5_%: expected 22P02', tbl;
      EXCEPTION WHEN data_exception THEN
        got_state := SQLSTATE;
        IF got_state <> '22P02' THEN
          RAISE EXCEPTION 'R5_%: expected 22P02, got %', tbl, got_state;
        END IF;
      END;
    END LOOP;
  END LOOP;
END $$;
DELETE FROM t_facts WHERE id = 4001;
DROP TABLE t_facts_tbl;

-- Format 1 parity + Sift Two-Level Aggregate check
DROP INDEX t_facts_sift;
SET sift.test_create_format1 = on;
CREATE INDEX t_facts_sift ON t_facts USING sift_col
  (id, entity_id, event_date, deleted_at, doc)
WITH (
  paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}'
);
ANALYZE t_facts;

SELECT * FROM pg_temp.check_10d('F1_P1_nested_lateral', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]')),
                        ('empty', daterange('2024-01-01', '2024-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.doc
  FROM t_facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN t_entities e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND f.entity_id IN (SELECT entity_id FROM t_group_members WHERE deleted_at IS NULL AND group_id = 10)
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
      FROM t_lmap
      WHERE mapped_cat IS NOT NULL
        AND t_lmap.etype = bf.etype
        AND t_lmap.src_cat = it.src_cat
        AND t_lmap.src_sub = it.src_sub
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
             avg(score) AS score, count(id) AS items_cnt
      FROM mapped_items GROUP BY id, entity_id, bperiod, cat, sub
      UNION ALL
      (SELECT id, entity_id, bperiod, cat, NULL::text AS sub,
              avg(score) AS score, count(id) AS items_cnt
       FROM mapped_items GROUP BY id, entity_id, bperiod, cat)
    ) AS t1
    UNION ALL
    (SELECT bf.id, bf.entity_id, bf.bperiod, NULL::text AS cat, NULL::text AS sub,
            avg(it.score) AS score, count(bf.id) AS items_cnt
     FROM base_facts bf
     JOIN LATERAL (
       SELECT score FROM jsonb_to_recordset(bf.doc -> 'items') AS it(score float8) WHERE it.score IS NOT NULL
     ) it ON true
     GROUP BY bf.id, bf.entity_id, bf.bperiod)
  ) AS t1
)
SELECT coalesce(a.cat, 'overall') AS cat, a.sub, ad.period,
       round(avg(a.score)::numeric, 6), sum(a.items_cnt)::int,
       coalesce(count(DISTINCT a.id), 0), count(DISTINCT a.entity_id)
FROM all_dates ad
LEFT JOIN arms a ON ad.period = a.bperiod
GROUP BY a.cat, a.sub, ad.period
ORDER BY 1, 2 NULLS FIRST, 3
$q$, true, false);

CREATE TABLE t_facts_tbl1 (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamp,
  doc jsonb
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_paths('t_facts_tbl1', 'doc', 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}');
INSERT INTO t_facts_tbl1 SELECT * FROM t_facts;
DO $$ BEGIN PERFORM sift.table_maintain('t_facts_tbl1'); END $$;
ANALYZE t_facts_tbl1;

SELECT * FROM pg_temp.check_10d('F1_R1_col_spine_left_null_arm_gb_cat', pg_temp.q_spine_left('t_facts', 'a.cat'), true, false, 3);
SET sift.agg_force = on;
SELECT * FROM pg_temp.check_10d('F1_R1_tbl_spine_left_null_arm_gb_cat', pg_temp.q_spine_left('t_facts_tbl1', 'a.cat'), true, false, 3);
RESET sift.agg_force;

DROP TABLE t_facts_tbl1, t_facts, t_lmap, t_group_members, t_entities;
DROP EXTENSION pg_sift_test;
RESET sift.enable_agg;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET jit;
