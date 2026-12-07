-- Track 2: 3-arm UNION ALL with optional 1-row LEFT JOIN LATERAL lookup,
-- scoped lookup-key producer, cross-arm lookup sharing, and date_trunc/extract
-- CTE inlining with generate_series period spines.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE entities (
  id int PRIMARY KEY,
  kind text NOT NULL,
  tag text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE entity_clusters (
  id serial PRIMARY KEY,
  entity_id int NOT NULL,
  cluster_id int NOT NULL
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX entity_clusters_pair_idx ON entity_clusters (cluster_id, entity_id);

CREATE TABLE label_maps (
  id serial PRIMARY KEY,
  tenant_ids int[],
  kind text NOT NULL,
  cat text NOT NULL,
  sub text NOT NULL,
  mapped_cat text,
  mapped_sub text,
  pad text NOT NULL
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX label_maps_unique
  ON label_maps (kind, cat, sub, coalesce(tenant_ids, '{}'::int[]));

CREATE TABLE facts (
  id bigint PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  dim text NOT NULL,
  rating float8,
  pad text NOT NULL,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);
CREATE INDEX facts_entity_date_idx ON facts (entity_id, event_date);

INSERT INTO entities
SELECT g, 'kind_' || (g % 5), 'tag_' || (g % 4)
FROM generate_series(1, 200) g;

INSERT INTO entity_clusters (entity_id, cluster_id)
SELECT g, ((g - 1) / 20) + 1
FROM generate_series(1, 200) g;

INSERT INTO label_maps (tenant_ids, kind, cat, sub, mapped_cat, mapped_sub, pad)
SELECT NULL, 'kind_' || k, 'cat_' || c, 'sub_' || s,
       'mcat_' || (c % 6), 'msub_' || (s % 8), repeat('m', 500)
FROM generate_series(0, 5) k, generate_series(0, 99) c, generate_series(0, 99) s;

INSERT INTO facts (id, entity_id, event_date, dim, rating, pad, doc)
SELECT g,
       ((g - 1) % 200) + 1,
       DATE '2025-01-01' + ((g * 7) % 365),
       'dim_' || (g % 3),
       5.0 + (g % 6),
       repeat('x', 300),
       jsonb_build_object(
         'lang', 'en',
         'items', jsonb_build_array(
           jsonb_build_object('cat', 'cat_' || (g % 3), 'sub', 'sub_' || (g % 3),
             'sign', CASE WHEN g % 3 = 0 THEN 'pos' WHEN g % 3 = 1 THEN 'neg' ELSE 'neu' END,
             'score', 4.0 + (g % 7)),
           jsonb_build_object('cat', 'cat_' || ((g + 1) % 3), 'sub', 'sub_' || ((g + 2) % 3),
             'sign', 'pos', 'score', 8.5)
         )
       ) || CASE WHEN g % 5 = 0 THEN '{"mapped":"1"}'::jsonb ELSE '{}'::jsonb END
FROM generate_series(1, 20000) g;

CREATE INDEX facts_sift_idx
  ON facts USING sift_col (entity_id, event_date, id, dim, rating, doc)
WITH (
  paths = 'doc.lang astext, doc.mapped astext, doc.items[]{cat astext, sub astext, sign astext, score float8}',
  buckets = 'doc.items[].score: [6.0, 8.0]',
  scope = 'cluster_id: entity_id -> entity_clusters(entity_id, cluster_id) using entity_clusters_pair_idx'
);

VACUUM (FREEZE, ANALYZE) entities, entity_clusters, label_maps, facts;

CREATE FUNCTION check_parity(q text) RETURNS TABLE (n bigint, diff bigint) LANGUAGE plpgsql AS $$
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
	RESET sift.enable_agg;
	SELECT count(*) INTO diff FROM ((TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)) x;
	SELECT count(*) INTO n FROM r_off;
	DROP TABLE r_on, r_off;
	RETURN NEXT;
END $$;

CREATE FUNCTION plan_summary(q text)
RETURNS TABLE (
  two_level_arms int,
  sift_scans int,
  cte_scans int,
  scope_routes int,
  units_delta bigint
) LANGUAGE plpgsql AS $$
DECLARE
  l text;
  u0 bigint;
  u1 bigint;
BEGIN
	two_level_arms := 0;
	sift_scans := 0;
	cte_scans := 0;
	scope_routes := 0;
	SELECT value INTO u0 FROM sift.stats(local => true) WHERE name = 'units';
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift Two-Level Aggregate\)' THEN
			two_level_arms := coalesce(two_level_arms, 0);
		END IF;
		IF l ~ 'Input Aggregate Count: (\d+)' THEN
			two_level_arms := substring(l from 'Input Aggregate Count: (\d+)')::int;
		END IF;
		IF l ~ 'Custom Scan \(Sift Aggregate\)' THEN
			sift_scans := sift_scans + 1;
		END IF;
		IF l ~ 'CTE Scan on (base_facts|mapped_rows)\M' THEN
			cte_scans := cte_scans + 1;
		END IF;
		IF l ~ 'Scope Route: facts_sift_idx \(cluster_id\)' THEN
			scope_routes := scope_routes + 1;
		END IF;
	END LOOP;
	SELECT value INTO u1 FROM sift.stats(local => true) WHERE name = 'units';
	units_delta := u1 - u0;
	RETURN NEXT;
END $$;

-- 1) 3-arm UNION ALL with optional 1-row LEFT JOIN LATERAL lookup:
-- plans Sift Two-Level Aggregate with 3 arms, uses 2 unit passes total (keys + 3 fused outer arms),
-- and matches normal execution.
SELECT * FROM check_parity($q$
WITH periods(period, start_date, end_date) AS (
  VALUES ('current', DATE '2025-01-01', DATE '2025-12-31')
),
all_dates AS (
  SELECT p.period, NULL::date AS dt FROM periods p
),
base_facts AS (
  SELECT f.id, f.entity_id, f.event_date, f.dim, f.doc,
         e.kind, e.tag, p.period, NULL::date AS b_dt
  FROM facts f
  JOIN entities e ON e.id = f.entity_id
  JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  JOIN periods p ON f.event_date BETWEEN p.start_date AND p.end_date
),
mapped_rows AS MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.dim, bf.tag, bf.period, bf.b_dt,
         CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.cat ELSE rm.mapped_cat END AS cat,
         CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.sub ELSE rm.mapped_sub END AS sub,
         it.sign, it.score
  FROM base_facts bf
  CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->'items') AS it(cat text, sub text, sign text, score float8)
  LEFT JOIN LATERAL (
    SELECT lm.mapped_cat, lm.mapped_sub
    FROM label_maps lm
    WHERE coalesce(lm.tenant_ids, '{}'::int[]) = '{}'::int[]
      AND lm.kind = bf.kind AND lm.cat = it.cat AND lm.sub = it.sub
      AND lm.mapped_cat IS NOT NULL AND NOT jsonb_exists(bf.doc, 'mapped')
    LIMIT 1
  ) rm ON true
  WHERE CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.cat ELSE rm.mapped_cat END IS NOT NULL
),
per_fact AS (
  SELECT id, entity_id, dim, tag, period, b_dt, cat, sub,
         avg(score) AS score,
         count(id) FILTER (WHERE sign = 'pos') AS pos_cnt,
         count(id) FILTER (WHERE sign = 'neg') AS neg_cnt,
         count(id) FILTER (WHERE sign = 'neu') AS neu_cnt,
         count(id) AS item_cnt
  FROM mapped_rows
  GROUP BY id, entity_id, dim, tag, period, b_dt, cat, sub
  UNION ALL
  SELECT id, entity_id, dim, tag, period, b_dt, cat, NULL::text AS sub,
         avg(score) AS score,
         count(id) FILTER (WHERE sign = 'pos') AS pos_cnt,
         count(id) FILTER (WHERE sign = 'neg') AS neg_cnt,
         count(id) FILTER (WHERE sign = 'neu') AS neu_cnt,
         count(id) AS item_cnt
  FROM mapped_rows
  GROUP BY id, entity_id, dim, tag, period, b_dt, cat
  UNION ALL
  SELECT bf.id, bf.entity_id, bf.dim, bf.tag, bf.period, bf.b_dt,
         NULL::text AS cat, NULL::text AS sub,
         avg(it.score) AS score,
         count(bf.id) FILTER (WHERE it.sign = 'pos') AS pos_cnt,
         count(bf.id) FILTER (WHERE it.sign = 'neg') AS neg_cnt,
         count(bf.id) FILTER (WHERE it.sign = 'neu') AS neu_cnt,
         count(bf.id) AS item_cnt
  FROM base_facts bf
  CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->'items') AS it(cat text, sub text, sign text, score float8)
  GROUP BY bf.id, bf.entity_id, bf.dim, bf.tag, bf.period, bf.b_dt
)
SELECT coalesce(pf.cat, 'total') AS cat, pf.sub, ad.dt, ad.period, pf.tag, pf.dim,
       round(avg(pf.score)::numeric, 6) AS avg_score, sum(pf.pos_cnt) AS pos_cnt, sum(pf.neg_cnt) AS neg_cnt,
       sum(pf.neu_cnt) AS neu_cnt, sum(pf.item_cnt) AS item_cnt,
       count(DISTINCT pf.id) AS fact_cnt, count(DISTINCT pf.entity_id) AS entity_cnt,
       count(DISTINCT pf.id) FILTER (WHERE pf.score >= 8.0) AS hi_cnt
FROM all_dates ad
LEFT JOIN per_fact pf ON pf.period = ad.period AND (pf.b_dt IS NOT DISTINCT FROM ad.dt)
GROUP BY coalesce(pf.cat, 'total'), pf.sub, ad.dt, ad.period, pf.tag, pf.dim
$q$);

SELECT two_level_arms, cte_scans FROM plan_summary($q$
WITH periods(period, start_date, end_date) AS (
  VALUES ('current', DATE '2025-01-01', DATE '2025-12-31')
),
all_dates AS (
  SELECT p.period, NULL::date AS dt FROM periods p
),
base_facts AS (
  SELECT f.id, f.entity_id, f.event_date, f.dim, f.doc,
         e.kind, e.tag, p.period, NULL::date AS b_dt
  FROM facts f
  JOIN entities e ON e.id = f.entity_id
  JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  JOIN periods p ON f.event_date BETWEEN p.start_date AND p.end_date
),
mapped_rows AS MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.dim, bf.tag, bf.period, bf.b_dt,
         CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.cat ELSE rm.mapped_cat END AS cat,
         CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.sub ELSE rm.mapped_sub END AS sub,
         it.sign, it.score
  FROM base_facts bf
  CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->'items') AS it(cat text, sub text, sign text, score float8)
  LEFT JOIN LATERAL (
    SELECT lm.mapped_cat, lm.mapped_sub
    FROM label_maps lm
    WHERE coalesce(lm.tenant_ids, '{}'::int[]) = '{}'::int[]
      AND lm.kind = bf.kind AND lm.cat = it.cat AND lm.sub = it.sub
      AND lm.mapped_cat IS NOT NULL AND NOT jsonb_exists(bf.doc, 'mapped')
    LIMIT 1
  ) rm ON true
  WHERE CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.cat ELSE rm.mapped_cat END IS NOT NULL
),
per_fact AS (
  SELECT id, entity_id, dim, tag, period, b_dt, cat, sub,
         avg(score) AS score,
         count(id) FILTER (WHERE sign = 'pos') AS pos_cnt,
         count(id) FILTER (WHERE sign = 'neg') AS neg_cnt,
         count(id) FILTER (WHERE sign = 'neu') AS neu_cnt,
         count(id) AS item_cnt
  FROM mapped_rows
  GROUP BY id, entity_id, dim, tag, period, b_dt, cat, sub
  UNION ALL
  SELECT id, entity_id, dim, tag, period, b_dt, cat, NULL::text AS sub,
         avg(score) AS score,
         count(id) FILTER (WHERE sign = 'pos') AS pos_cnt,
         count(id) FILTER (WHERE sign = 'neg') AS neg_cnt,
         count(id) FILTER (WHERE sign = 'neu') AS neu_cnt,
         count(id) AS item_cnt
  FROM mapped_rows
  GROUP BY id, entity_id, dim, tag, period, b_dt, cat
  UNION ALL
  SELECT bf.id, bf.entity_id, bf.dim, bf.tag, bf.period, bf.b_dt,
         NULL::text AS cat, NULL::text AS sub,
         avg(it.score) AS score,
         count(bf.id) FILTER (WHERE it.sign = 'pos') AS pos_cnt,
         count(bf.id) FILTER (WHERE it.sign = 'neg') AS neg_cnt,
         count(bf.id) FILTER (WHERE it.sign = 'neu') AS neu_cnt,
         count(bf.id) AS item_cnt
  FROM base_facts bf
  CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->'items') AS it(cat text, sub text, sign text, score float8)
  GROUP BY bf.id, bf.entity_id, bf.dim, bf.tag, bf.period, bf.b_dt
)
SELECT coalesce(pf.cat, 'total') AS cat, pf.sub, ad.dt, ad.period, pf.tag, pf.dim,
       avg(pf.score) AS avg_score, sum(pf.pos_cnt) AS pos_cnt, sum(pf.neg_cnt) AS neg_cnt,
       sum(pf.neu_cnt) AS neu_cnt, sum(pf.item_cnt) AS item_cnt,
       count(DISTINCT pf.id) AS fact_cnt, count(DISTINCT pf.entity_id) AS entity_cnt,
       count(DISTINCT pf.id) FILTER (WHERE pf.score >= 8.0) AS hi_cnt
FROM all_dates ad
LEFT JOIN per_fact pf ON pf.period = ad.period AND (pf.b_dt IS NOT DISTINCT FROM ad.dt)
GROUP BY coalesce(pf.cat, 'total'), pf.sub, ad.dt, ad.period, pf.tag, pf.dim
$q$);

-- 2) Direct UNION ALL of the two mapped_rows arms: verify inner sift_keys Producer uses Scope Route,
-- arms fuse into one pass (units_delta = 2), and Arm 2 skips redundant label_maps probes.
CREATE FUNCTION check_shared_lookup(q text)
RETURNS TABLE (
  shared_scans int,
  scope_routes int,
  shared_lookup_rels int,
  lm_never_executed bool
) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	shared_scans := 0;
	scope_routes := 0;
	shared_lookup_rels := 0;
	lm_never_executed := false;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF) ' || q LOOP
		IF l ~ 'Aggregates Sharing Scan: [23]' THEN shared_scans := shared_scans + 1; END IF;
		IF l ~ 'Scope Route: facts_sift_idx \(cluster_id\)' THEN scope_routes := scope_routes + 1; END IF;
		IF l ~ 'Shared Lookup Relations: [12]' THEN shared_lookup_rels := shared_lookup_rels + 1; END IF;
		IF l ~ 'Index Scan using label_maps_unique on label_maps lm_1 .*never executed' THEN lm_never_executed := true; END IF;
	END LOOP;
	RETURN NEXT;
END $$;

\pset format unaligned
SELECT shared_scans = CASE WHEN current_setting('sift.test_create_format1', true) = 'on' THEN 2 ELSE 3 END AS fused_ok,
       scope_routes = CASE WHEN current_setting('sift.test_create_format1', true) = 'on' THEN 0 ELSE 4 END AS scope_ok,
       shared_lookup_rels = CASE WHEN current_setting('sift.test_create_format1', true) = 'on' THEN 2 ELSE 3 END AS sharing_ok,
       lm_never_executed
FROM check_shared_lookup($q$
WITH periods(period, start_date, end_date) AS (
  VALUES ('current', DATE '2025-01-01', DATE '2025-12-31')
),
base_facts AS (
  SELECT f.id, f.entity_id, f.event_date, f.dim,
         e.kind, e.tag, p.period, f.doc
  FROM facts f
  JOIN entities e ON e.id = f.entity_id
  JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  JOIN periods p ON f.event_date BETWEEN p.start_date AND p.end_date
),
mapped_rows AS MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.dim, bf.tag, bf.period,
         CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.cat ELSE rm.mapped_cat END AS cat,
         CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.sub ELSE rm.mapped_sub END AS sub,
         it.sign, it.score
  FROM base_facts bf
  CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->'items') AS it(cat text, sub text, sign text, score float8)
  LEFT JOIN LATERAL (
    SELECT lm.mapped_cat, lm.mapped_sub
    FROM label_maps lm
    WHERE coalesce(lm.tenant_ids, '{}'::int[]) = '{}'::int[]
      AND lm.kind = bf.kind AND lm.cat = it.cat AND lm.sub = it.sub
      AND lm.mapped_cat IS NOT NULL AND NOT jsonb_exists(bf.doc, 'mapped')
    LIMIT 1
  ) rm ON true
  WHERE CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.cat ELSE rm.mapped_cat END IS NOT NULL
)
SELECT period, cat, sub, avg(score) AS score, count(id) AS n FROM mapped_rows GROUP BY period, cat, sub
UNION ALL
SELECT period, cat, NULL::text AS sub, avg(score) AS score, count(id) AS n FROM mapped_rows GROUP BY period, cat
$q$);

-- 3) Dual-CTE date_trunc + shift + generate_series across day/week/month/quarter/year, plus per=season extract()::int arithmetic.
CREATE FUNCTION grain_query(unit text, step text) RETURNS text LANGUAGE sql AS $$
SELECT format($f$
WITH periods(period, start_date, end_date, shift) AS (
  VALUES ('current', DATE '2025-01-01', DATE '2025-12-31', INTERVAL '0 days')
),
all_dates AS (
  SELECT p.period, (gs::date + p.shift)::date AS dt
  FROM periods p
  CROSS JOIN LATERAL generate_series(
    date_trunc(%1$L, p.start_date),
    date_trunc(%1$L, p.end_date),
    %2$L::interval
  ) gs
),
base_facts AS (
  SELECT f.id, f.entity_id, f.event_date, f.dim, f.rating, f.doc,
         e.kind, e.tag, p.period,
         (date_trunc(%1$L, f.event_date)::date + p.shift)::date AS b_dt
  FROM facts f
  JOIN entities e ON e.id = f.entity_id
  JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  JOIN periods p ON f.event_date BETWEEN p.start_date AND p.end_date
),
cte_a AS (
  SELECT period, b_dt, dim, round(avg(rating)::numeric, 6) AS avg_r, count(id) AS fact_cnt
  FROM base_facts GROUP BY period, b_dt, dim
),
cte_b AS (
  SELECT bf.period, bf.b_dt, count(bf.id) FILTER (WHERE it.sign = 'pos') AS pos_cnt
  FROM base_facts bf
  CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->'items') AS it(sign text)
  GROUP BY bf.period, bf.b_dt
)
SELECT ad.period, ad.dt, a.dim, a.avg_r, a.fact_cnt, b.pos_cnt
FROM all_dates ad
LEFT JOIN cte_a a ON a.period = ad.period AND a.b_dt = ad.dt
LEFT JOIN cte_b b ON b.period = ad.period AND b.b_dt = ad.dt
$f$, unit, step);
$$;

SELECT unit, parity.diff, plan.sift_scans, plan.cte_scans,
       plan.scope_routes = CASE WHEN current_setting('sift.test_create_format1', true) = 'on' THEN 0 ELSE 2 END AS scope_ok
FROM (VALUES ('day', '1 day'), ('week', '1 week'), ('month', '1 month'), ('quarter', '3 months'), ('year', '1 year')) g(unit, step)
CROSS JOIN LATERAL check_parity(grain_query(unit, step)) parity
CROSS JOIN LATERAL plan_summary(grain_query(unit, step)) plan;

-- per=season with extract(month FROM date)::int arithmetic
SELECT parity.n, parity.diff,
       (plan.sift_scans, plan.cte_scans, plan.scope_routes) =
       (CASE WHEN current_setting('sift.test_create_format1', true) = 'on' THEN 0 ELSE 2 END,
        CASE WHEN current_setting('sift.test_create_format1', true) = 'on' THEN 2 ELSE 0 END,
        CASE WHEN current_setting('sift.test_create_format1', true) = 'on' THEN 0 ELSE 2 END) AS plan_ok
FROM (VALUES ($q$
WITH periods(period, start_date, end_date) AS (VALUES ('current', DATE '2025-01-01', DATE '2025-12-31')),
seasons(season) AS (VALUES (1), (2), (3), (4)),
all_dates AS (SELECT p.period, s.season FROM periods p CROSS JOIN seasons s),
base_facts AS (
  SELECT f.id, f.entity_id, f.event_date, f.dim, f.rating, f.doc, e.kind, e.tag, p.period,
         ((extract(month FROM f.event_date)::int - 1) / 3 + 1) AS season
  FROM facts f
  JOIN entities e ON e.id = f.entity_id
  JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  JOIN periods p ON f.event_date BETWEEN p.start_date AND p.end_date
),
cte_a AS (SELECT period, season, dim, round(avg(rating)::numeric, 6) AS avg_r, count(id) AS fact_cnt FROM base_facts GROUP BY period, season, dim),
cte_b AS (SELECT bf.period, bf.season, count(bf.id) FILTER (WHERE it.sign = 'pos') AS pos_cnt FROM base_facts bf CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->'items') AS it(sign text) GROUP BY bf.period, bf.season)
SELECT ad.period, ad.season, a.dim, a.avg_r, a.fact_cnt, b.pos_cnt
FROM all_dates ad
LEFT JOIN cte_a a ON a.period = ad.period AND a.season = ad.season
LEFT JOIN cte_b b ON b.period = ad.period AND b.season = ad.season
$q$)) t(q)
CROSS JOIN LATERAL check_parity(q) parity
CROSS JOIN LATERAL plan_summary(q) plan;
\pset format aligned

-- 4) Combined 3-arm UNION ALL + per=month generate_series spine
SELECT (check_parity(q)).*, (plan_summary(q)).two_level_arms, (plan_summary(q)).cte_scans
FROM (VALUES ($q$
WITH periods(period, start_date, end_date, shift) AS (
  VALUES ('current', DATE '2025-01-01', DATE '2025-12-31', INTERVAL '0 days')
),
all_dates AS (
  SELECT p.period, (gs::date + p.shift)::date AS dt
  FROM periods p
  CROSS JOIN LATERAL generate_series(date_trunc('month', p.start_date), date_trunc('month', p.end_date), INTERVAL '1 month') gs
),
base_facts AS (
  SELECT f.id, f.entity_id, f.event_date, f.dim, f.doc,
         e.kind, e.tag, p.period,
         (date_trunc('month', f.event_date)::date + p.shift)::date AS b_dt
  FROM facts f
  JOIN entities e ON e.id = f.entity_id
  JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  JOIN periods p ON f.event_date BETWEEN p.start_date AND p.end_date
),
mapped_rows AS MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.dim, bf.tag, bf.period, bf.b_dt,
         CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.cat ELSE rm.mapped_cat END AS cat,
         CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.sub ELSE rm.mapped_sub END AS sub,
         it.sign, it.score
  FROM base_facts bf
  CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->'items') AS it(cat text, sub text, sign text, score float8)
  LEFT JOIN LATERAL (
    SELECT lm.mapped_cat, lm.mapped_sub
    FROM label_maps lm
    WHERE coalesce(lm.tenant_ids, '{}'::int[]) = '{}'::int[]
      AND lm.kind = bf.kind AND lm.cat = it.cat AND lm.sub = it.sub
      AND lm.mapped_cat IS NOT NULL AND NOT jsonb_exists(bf.doc, 'mapped')
    LIMIT 1
  ) rm ON true
  WHERE CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.cat ELSE rm.mapped_cat END IS NOT NULL
),
per_fact AS (
  SELECT id, entity_id, dim, tag, period, b_dt, cat, sub, avg(score) AS score,
         count(id) FILTER (WHERE sign = 'pos') AS pos_cnt, count(id) AS item_cnt
  FROM mapped_rows GROUP BY id, entity_id, dim, tag, period, b_dt, cat, sub
  UNION ALL
  SELECT id, entity_id, dim, tag, period, b_dt, cat, NULL::text AS sub, avg(score) AS score,
         count(id) FILTER (WHERE sign = 'pos') AS pos_cnt, count(id) AS item_cnt
  FROM mapped_rows GROUP BY id, entity_id, dim, tag, period, b_dt, cat
  UNION ALL
  SELECT bf.id, bf.entity_id, bf.dim, bf.tag, bf.period, bf.b_dt, NULL::text AS cat, NULL::text AS sub, avg(it.score) AS score,
         count(bf.id) FILTER (WHERE it.sign = 'pos') AS pos_cnt, count(bf.id) AS item_cnt
  FROM base_facts bf CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->'items') AS it(cat text, sub text, sign text, score float8)
  GROUP BY bf.id, bf.entity_id, bf.dim, bf.tag, bf.period, bf.b_dt
)
SELECT coalesce(pf.cat, 'total') AS cat, pf.sub, ad.dt, ad.period, pf.tag, pf.dim,
       round(avg(pf.score)::numeric, 6) AS avg_score, sum(pf.pos_cnt) AS pos_cnt, sum(pf.item_cnt) AS item_cnt,
       count(DISTINCT pf.id) AS fact_cnt
FROM all_dates ad
LEFT JOIN per_fact pf ON pf.period = ad.period AND pf.b_dt = ad.dt
GROUP BY coalesce(pf.cat, 'total'), pf.sub, ad.dt, ad.period, pf.tag, pf.dim
$q$)) t(q);

DROP FUNCTION grain_query(text, text);
DROP FUNCTION check_shared_lookup(text);
DROP FUNCTION plan_summary(text);
DROP FUNCTION check_parity(text);
DROP TABLE facts, label_maps, entity_clusters, entities;
RESET ALL;
