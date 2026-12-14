-- Format 2.3 list_lookup + element_enum sift_preagg eligibility/costing and
-- array-dimension unnest lazy-probe invariance:
-- (a1) single entity_id with buckets + NULL dimension key,
-- (a2) multi entity_id IN (...),
-- (b)  array-dimension LEFT JOIN LATERAL unnest(e.tags) wrapped in jsonb_build_object,
-- (c)  two-period comparison + outer WHERE filter,
-- (d)  preagg-bypassed query with extra fact filter + unnest(e.tags):
--      dim_mappings lazy probes stay invariant (<= 1.05x) as tags grow from 1 to 8.
-- requires: build col
\pset format unaligned
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TABLE dim_entities (
  id int PRIMARY KEY,
  etype text NOT NULL,
  tags text[] NOT NULL
);

CREATE TABLE group_members (
  group_id int NOT NULL,
  entity_id int NOT NULL,
  deleted_at timestamp
);
CREATE UNIQUE INDEX group_members_active
  ON group_members (entity_id, group_id)
  WHERE deleted_at IS NULL;

CREATE TABLE dim_mappings (
  id int PRIMARY KEY,
  etype text NOT NULL,
  raw_cat text NOT NULL,
  raw_sub text NOT NULL,
  mapped_cat text,
  mapped_sub text,
  scope_ids int[]
);
CREATE UNIQUE INDEX dim_mappings_uniq
  ON dim_mappings (etype, raw_cat, raw_sub)
  WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL;

CREATE TABLE facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  source_id int NOT NULL,
  deleted_at timestamp,
  payload jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO dim_entities
SELECT i,
       CASE WHEN i % 2 = 0 THEN 'type_a' ELSE 'type_b' END,
       ARRAY[
         'tag_' || (i % 4), 'tag_' || ((i + 1) % 4),
         'tag_' || ((i + 2) % 4), 'tag_' || ((i + 3) % 4),
         'tag_' || (4 + (i % 4)), 'tag_' || (4 + ((i + 1) % 4)),
         'tag_' || (4 + ((i + 2) % 4)), 'tag_' || (4 + ((i + 3) % 4))
       ]
FROM generate_series(1, 32) i;

INSERT INTO group_members
SELECT 10, i, NULL FROM generate_series(1, 32) i;

INSERT INTO dim_mappings
SELECT i,
       CASE WHEN i % 2 = 0 THEN 'type_a' ELSE 'type_b' END,
       'rc_' || (i / 10),
       'rs_' || (i % 10),
       'mc_' || (i % 8),
       'ms_' || (i % 4),
       NULL::int[]
FROM generate_series(1, 5000) i;

INSERT INTO facts
SELECT g,
       1 + ((g - 1) / 128),
       date '2025-01-01' + ((g - 1) % 365),
       1 + (g % 4),
       NULL,
       CASE WHEN g % 3 = 0 THEN '{"mapped": true}'::jsonb ELSE '{}'::jsonb END ||
       jsonb_build_object(
         'elements', jsonb_build_array(
           jsonb_build_object('cat', 'rc_' || (1 + (g % 20)), 'sub', 'rs_' || (g % 10), 'grade', 'high', 'score', 9.0),
           jsonb_build_object('cat', 'rc_' || (1 + ((g + 1) % 20)), 'sub', 'rs_' || ((g + 1) % 10), 'grade', 'low', 'score', 5.0),
           jsonb_build_object('cat', 'rc_' || (1 + ((g + 2) % 20)), 'sub', 'rs_' || ((g + 2) % 10), 'grade', 'mid', 'score', 7.0)
         )
       )
FROM generate_series(1, 4096) g;

CREATE INDEX dim_entities_journal ON dim_entities USING sift_col (id) WITH (track_changes = id);
CREATE INDEX dim_mappings_journal ON dim_mappings USING sift_col (id) WITH (track_changes = id);

VACUUM (FREEZE, ANALYZE) dim_entities, dim_mappings, group_members, facts;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, source_id, deleted_at, payload)
WITH (
  key_order = 'entity_id, event_date',
  preagg = 'off',
  paths = 'payload.mapped astext, payload.elements[]{cat astext, sub astext, grade astext, score float8}'
);

CREATE INDEX facts_list_preagg ON facts USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
WITH (
  base = 'facts_col',
  unnest = 'payload.elements',
  dims = 'mapped_cat, mapped_sub',
  measures = 'avg(score), count(score), buckets(score, 6.0, 8.0), per_fact',
  element_enum = 'grade',
  list_lookup = 'entity_id -> dim_entities(id, etype) | dim_mappings(etype, raw_cat=cat, raw_sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[] AND mapped_cat IS NOT NULL bypass payload.mapped',
  granularity = 'granule'
) WHERE deleted_at IS NULL;

ANALYZE dim_entities, dim_mappings, group_members, facts;

CREATE FUNCTION pg_temp.check_preagg_case(
  label text,
  q text,
  OUT case_name text,
  OUT preagg_ok bool,
  OUT preagg_scanned bool,
  OUT zero_mapping_probes bool,
  OUT parity bool
) LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  two jsonb;
  p0 bigint;
  p1 bigint;
  m0 bigint;
  m1 bigint;
  diff_cnt bigint;
BEGIN
  case_name := label;
  PERFORM set_config('sift.enable_agg', 'on', true);
  p0 := pg_stat_get_xact_numscans('facts_list_preagg'::regclass);
  m0 := pg_stat_get_xact_numscans('dim_mappings_uniq'::regclass);
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
  p1 := pg_stat_get_xact_numscans('facts_list_preagg'::regclass);
  m1 := pg_stat_get_xact_numscans('dim_mappings_uniq'::regclass);
  two := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
  preagg_ok := two IS NOT NULL
    AND COALESCE((two->>'Pre-Aggregated Granules')::int, 0) > 0
    AND COALESCE((two->>'Stored Preaggregate Arms')::int, 0) = 3;
  preagg_scanned := (p1 - p0) > 0;
  zero_mapping_probes := (m1 - m0) = 0;

  EXECUTE 'CREATE TEMP TABLE _sift_act ON COMMIT DROP AS ' || q;
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE 'CREATE TEMP TABLE _sift_exp ON COMMIT DROP AS ' || q;
  PERFORM set_config('sift.enable_agg', 'on', true);
  SELECT count(*) INTO diff_cnt FROM (
    (SELECT * FROM _sift_act EXCEPT ALL SELECT * FROM _sift_exp)
    UNION ALL
    (SELECT * FROM _sift_exp EXCEPT ALL SELECT * FROM _sift_act)
  ) d;
  parity := diff_cnt = 0;
  DROP TABLE _sift_act, _sift_exp;
END $$;

-- (a1) Single entity_id with buckets + NULL dimension key.
SELECT * FROM pg_temp.check_preagg_case('single_entity', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.payload
  FROM facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN dim_entities e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND f.entity_id = 1
    AND f.event_date BETWEEN '2025-01-01' AND '2025-12-31'
),
mapped_rows AS MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.bperiod, mo.cat, mo.sub, mo.grade, mo.score
  FROM base_facts bf
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(bf.payload, 'mapped') THEN it.cat ELSE m.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(bf.payload, 'mapped') THEN it.sub ELSE m.mapped_sub END AS sub,
           it.grade, it.score
    FROM LATERAL (
      SELECT x.cat, x.sub, x.grade, x.score
      FROM jsonb_to_recordset(bf.payload->'elements') AS x(cat text, sub text, grade text, score float8)
      WHERE x.score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT dm.mapped_cat, dm.mapped_sub
      FROM dim_mappings dm
      WHERE COALESCE(dm.scope_ids, '{}'::int[]) = '{}'::int[]
        AND dm.mapped_cat IS NOT NULL
        AND dm.etype = bf.etype
        AND dm.raw_cat = it.cat
        AND dm.raw_sub = it.sub
        AND NOT jsonb_exists(bf.payload, 'mapped')
      LIMIT 1
    ) m ON true
  ) mo ON true
),
rolled AS (
  SELECT id, entity_id, bperiod, cat, sub, avg(score) AS score,
         count(id) FILTER (WHERE grade = 'high') AS hi_cnt
  FROM mapped_rows WHERE cat IS NOT NULL GROUP BY id, entity_id, bperiod, cat, sub
  UNION ALL
  SELECT id, entity_id, bperiod, cat, NULL::text, avg(score),
         count(id) FILTER (WHERE grade = 'high')
  FROM mapped_rows WHERE cat IS NOT NULL GROUP BY id, entity_id, bperiod, cat
  UNION ALL
  SELECT id, entity_id, bperiod, NULL::text, NULL::text, avg(score),
         count(id) FILTER (WHERE grade = 'high')
  FROM mapped_rows GROUP BY id, entity_id, bperiod
)
SELECT COALESCE(r.cat, 'overall') AS cat, r.sub, ad.period, NULL::jsonb AS dim,
       round(avg(r.score)::numeric, 6) AS val,
       sum(r.hi_cnt)::int AS hi,
       count(DISTINCT r.id) AS facts_cnt,
       count(DISTINCT r.entity_id) AS ent_cnt,
       count(DISTINCT r.id) FILTER (WHERE r.score >= 8.0) AS b_hi,
       count(DISTINCT r.id) FILTER (WHERE r.score < 6.0) AS b_lo,
       count(DISTINCT r.id) FILTER (WHERE r.score > 6.0 AND r.score < 8.0) AS b_mid,
       count(DISTINCT r.id) FILTER (WHERE r.score <= 6.0) AS b_le
FROM all_dates ad
LEFT JOIN rolled r ON r.bperiod = ad.period
GROUP BY r.cat, r.sub, ad.period, NULL::jsonb
$q$);

-- (a2) Multi entity_id IN (...).
SELECT * FROM pg_temp.check_preagg_case('multi_entity', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.payload
  FROM facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN dim_entities e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND f.entity_id IN (1, 2, 3, 4)
    AND f.event_date BETWEEN '2025-01-01' AND '2025-12-31'
),
mapped_rows AS MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.bperiod, mo.cat, mo.sub, mo.grade, mo.score
  FROM base_facts bf
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(bf.payload, 'mapped') THEN it.cat ELSE m.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(bf.payload, 'mapped') THEN it.sub ELSE m.mapped_sub END AS sub,
           it.grade, it.score
    FROM LATERAL (
      SELECT x.cat, x.sub, x.grade, x.score
      FROM jsonb_to_recordset(bf.payload->'elements') AS x(cat text, sub text, grade text, score float8)
      WHERE x.score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT dm.mapped_cat, dm.mapped_sub
      FROM dim_mappings dm
      WHERE COALESCE(dm.scope_ids, '{}'::int[]) = '{}'::int[]
        AND dm.mapped_cat IS NOT NULL
        AND dm.etype = bf.etype
        AND dm.raw_cat = it.cat
        AND dm.raw_sub = it.sub
        AND NOT jsonb_exists(bf.payload, 'mapped')
      LIMIT 1
    ) m ON true
  ) mo ON true
),
rolled AS (
  SELECT id, entity_id, bperiod, cat, sub, avg(score) AS score,
         count(id) FILTER (WHERE grade = 'high') AS hi_cnt
  FROM mapped_rows WHERE cat IS NOT NULL GROUP BY id, entity_id, bperiod, cat, sub
  UNION ALL
  SELECT id, entity_id, bperiod, cat, NULL::text, avg(score),
         count(id) FILTER (WHERE grade = 'high')
  FROM mapped_rows WHERE cat IS NOT NULL GROUP BY id, entity_id, bperiod, cat
  UNION ALL
  SELECT id, entity_id, bperiod, NULL::text, NULL::text, avg(score),
         count(id) FILTER (WHERE grade = 'high')
  FROM mapped_rows GROUP BY id, entity_id, bperiod
)
SELECT COALESCE(r.cat, 'overall') AS cat, r.sub, ad.period,
       round(avg(r.score)::numeric, 6) AS val,
       sum(r.hi_cnt)::int AS hi,
       count(DISTINCT r.id) AS facts_cnt,
       count(DISTINCT r.entity_id) AS ent_cnt
FROM all_dates ad
LEFT JOIN rolled r ON r.bperiod = ad.period
GROUP BY r.cat, r.sub, ad.period
$q$);

-- (b) Array-dimension UNNEST(e.tags) wrapped in jsonb_build_object.
SELECT * FROM pg_temp.check_preagg_case('dim_tag_unnest', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype,
         CASE WHEN t.tag IS NULL THEN NULL ELSE jsonb_build_object('tag', t.tag) END AS dim,
         f.payload
  FROM facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN dim_entities e ON e.id = f.entity_id
  LEFT JOIN LATERAL unnest(e.tags) AS t(tag) ON true
  WHERE f.deleted_at IS NULL
    AND f.entity_id IN (SELECT entity_id FROM group_members WHERE deleted_at IS NULL AND group_id = 10)
    AND f.event_date BETWEEN '2025-01-01' AND '2025-12-31'
),
mapped_rows AS MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.bperiod, bf.dim, mo.cat, mo.sub, mo.grade, mo.score
  FROM base_facts bf
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(bf.payload, 'mapped') THEN it.cat ELSE m.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(bf.payload, 'mapped') THEN it.sub ELSE m.mapped_sub END AS sub,
           it.grade, it.score
    FROM LATERAL (
      SELECT x.cat, x.sub, x.grade, x.score
      FROM jsonb_to_recordset(bf.payload->'elements') AS x(cat text, sub text, grade text, score float8)
      WHERE x.score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT dm.mapped_cat, dm.mapped_sub
      FROM dim_mappings dm
      WHERE COALESCE(dm.scope_ids, '{}'::int[]) = '{}'::int[]
        AND dm.mapped_cat IS NOT NULL
        AND dm.etype = bf.etype
        AND dm.raw_cat = it.cat
        AND dm.raw_sub = it.sub
        AND NOT jsonb_exists(bf.payload, 'mapped')
      LIMIT 1
    ) m ON true
  ) mo ON true
),
rolled AS (
  SELECT id, entity_id, bperiod, dim, cat, sub, avg(score) AS score,
         count(id) FILTER (WHERE grade = 'high') AS hi_cnt
  FROM mapped_rows WHERE cat IS NOT NULL GROUP BY id, entity_id, bperiod, dim, cat, sub
  UNION ALL
  SELECT id, entity_id, bperiod, dim, cat, NULL::text, avg(score),
         count(id) FILTER (WHERE grade = 'high')
  FROM mapped_rows WHERE cat IS NOT NULL GROUP BY id, entity_id, bperiod, dim, cat
  UNION ALL
  SELECT id, entity_id, bperiod, dim, NULL::text, NULL::text, avg(score),
         count(id) FILTER (WHERE grade = 'high')
  FROM mapped_rows GROUP BY id, entity_id, bperiod, dim
)
SELECT COALESCE(r.cat, 'overall') AS cat, r.sub, ad.period, r.dim,
       round(avg(r.score)::numeric, 6) AS val,
       sum(r.hi_cnt)::int AS hi,
       count(DISTINCT r.id) AS facts_cnt
FROM all_dates ad
LEFT JOIN rolled r ON r.bperiod = ad.period
GROUP BY r.cat, r.sub, ad.period, r.dim
$q$);

-- (c) Two-period trend comparison + outer WHERE filter.
SELECT * FROM pg_temp.check_preagg_case('trend_outer_where', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.payload
  FROM facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN dim_entities e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND f.entity_id IN (SELECT entity_id FROM group_members WHERE deleted_at IS NULL AND group_id = 10)
    AND f.event_date BETWEEN '2025-01-01' AND '2025-12-31'
),
mapped_rows AS MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.bperiod, mo.cat, mo.sub, mo.grade, mo.score
  FROM base_facts bf
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(bf.payload, 'mapped') THEN it.cat ELSE m.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(bf.payload, 'mapped') THEN it.sub ELSE m.mapped_sub END AS sub,
           it.grade, it.score
    FROM LATERAL (
      SELECT x.cat, x.sub, x.grade, x.score
      FROM jsonb_to_recordset(bf.payload->'elements') AS x(cat text, sub text, grade text, score float8)
      WHERE x.score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT dm.mapped_cat, dm.mapped_sub
      FROM dim_mappings dm
      WHERE COALESCE(dm.scope_ids, '{}'::int[]) = '{}'::int[]
        AND dm.mapped_cat IS NOT NULL
        AND dm.etype = bf.etype
        AND dm.raw_cat = it.cat
        AND dm.raw_sub = it.sub
        AND NOT jsonb_exists(bf.payload, 'mapped')
      LIMIT 1
    ) m ON true
  ) mo ON true
),
rolled AS (
  SELECT id, entity_id, bperiod, cat, sub, avg(score) AS score,
         count(id) FILTER (WHERE grade = 'high') AS hi_cnt
  FROM mapped_rows WHERE cat IS NOT NULL GROUP BY id, entity_id, bperiod, cat, sub
  UNION ALL
  SELECT id, entity_id, bperiod, cat, NULL::text, avg(score),
         count(id) FILTER (WHERE grade = 'high')
  FROM mapped_rows WHERE cat IS NOT NULL GROUP BY id, entity_id, bperiod, cat
  UNION ALL
  SELECT id, entity_id, bperiod, NULL::text, NULL::text, avg(score),
         count(id) FILTER (WHERE grade = 'high')
  FROM mapped_rows GROUP BY id, entity_id, bperiod
),
grouped AS (
  SELECT COALESCE(r.cat, 'overall') AS cat, r.sub, ad.period,
         round(avg(r.score)::numeric, 6) AS val,
         sum(r.hi_cnt)::int AS hi,
         count(DISTINCT r.id) AS facts_cnt
  FROM all_dates ad
  LEFT JOIN rolled r ON r.bperiod = ad.period
  GROUP BY r.cat, r.sub, ad.period
)
SELECT cur.cat, cur.sub, cur.val, prev.val AS prev_val, cur.val - prev.val AS delta
FROM grouped cur
LEFT JOIN grouped prev
  ON prev.cat = cur.cat AND prev.sub IS NOT DISTINCT FROM cur.sub AND prev.period = 'prev'
WHERE cur.period = 'cur' AND (cur.val - prev.val) IS NOT NULL
$q$);

-- (d) Preagg-bypassed query (extra fact filter source_id = 1 + UNNEST(e.tags)):
-- dim_mappings lazy probes must be invariant (<= 1.05x) when tags grow from 1 to 8.
CREATE FUNCTION pg_temp.run_bypass_case(
  OUT probes bigint,
  OUT parity bool
) LANGUAGE plpgsql AS $$
DECLARE
  q text := $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype,
         CASE WHEN t.tag IS NULL THEN NULL ELSE jsonb_build_object('tag', t.tag) END AS dim,
         f.payload
  FROM facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN dim_entities e ON e.id = f.entity_id
  LEFT JOIN LATERAL unnest(e.tags) AS t(tag) ON true
  WHERE f.deleted_at IS NULL
    AND f.source_id = 1
    AND f.entity_id IN (SELECT entity_id FROM group_members WHERE deleted_at IS NULL AND group_id = 10)
    AND f.event_date BETWEEN '2025-01-01' AND '2025-12-31'
),
mapped_rows AS MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.bperiod, bf.dim, mo.cat, mo.sub, mo.grade, mo.score
  FROM base_facts bf
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(bf.payload, 'mapped') THEN it.cat ELSE m.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(bf.payload, 'mapped') THEN it.sub ELSE m.mapped_sub END AS sub,
           it.grade, it.score
    FROM LATERAL (
      SELECT x.cat, x.sub, x.grade, x.score
      FROM jsonb_to_recordset(bf.payload->'elements') AS x(cat text, sub text, grade text, score float8)
      WHERE x.score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT dm.mapped_cat, dm.mapped_sub
      FROM dim_mappings dm
      WHERE COALESCE(dm.scope_ids, '{}'::int[]) = '{}'::int[]
        AND dm.mapped_cat IS NOT NULL
        AND dm.etype = bf.etype
        AND dm.raw_cat = it.cat
        AND dm.raw_sub = it.sub
        AND NOT jsonb_exists(bf.payload, 'mapped')
      LIMIT 1
    ) m ON true
  ) mo ON true
),
rolled AS (
  SELECT id, entity_id, bperiod, dim, cat, sub, avg(score) AS score,
         count(id) FILTER (WHERE grade = 'high') AS hi_cnt
  FROM mapped_rows WHERE cat IS NOT NULL GROUP BY id, entity_id, bperiod, dim, cat, sub
  UNION ALL
  SELECT id, entity_id, bperiod, dim, cat, NULL::text, avg(score),
         count(id) FILTER (WHERE grade = 'high')
  FROM mapped_rows WHERE cat IS NOT NULL GROUP BY id, entity_id, bperiod, dim, cat
  UNION ALL
  SELECT id, entity_id, bperiod, dim, NULL::text, NULL::text, avg(score),
         count(id) FILTER (WHERE grade = 'high')
  FROM mapped_rows GROUP BY id, entity_id, bperiod, dim
)
SELECT COALESCE(r.cat, 'overall') AS cat, r.sub, ad.period, r.dim,
       round(avg(r.score)::numeric, 6) AS val,
       sum(r.hi_cnt)::int AS hi,
       count(DISTINCT r.id) AS facts_cnt
FROM all_dates ad
LEFT JOIN rolled r ON r.bperiod = ad.period
GROUP BY r.cat, r.sub, ad.period, r.dim
$q$;
  m0 bigint;
  m1 bigint;
  diff_cnt bigint;
BEGIN
  PERFORM set_config('sift.enable_agg', 'on', true);
  m0 := pg_stat_get_xact_numscans('dim_mappings_uniq'::regclass);
  EXECUTE 'CREATE TEMP TABLE _sift_act ON COMMIT DROP AS ' || q;
  m1 := pg_stat_get_xact_numscans('dim_mappings_uniq'::regclass);
  probes := m1 - m0;
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE 'CREATE TEMP TABLE _sift_exp ON COMMIT DROP AS ' || q;
  PERFORM set_config('sift.enable_agg', 'on', true);
  SELECT count(*) INTO diff_cnt FROM (
    (SELECT * FROM _sift_act EXCEPT ALL SELECT * FROM _sift_exp)
    UNION ALL
    (SELECT * FROM _sift_exp EXCEPT ALL SELECT * FROM _sift_act)
  ) d;
  parity := diff_cnt = 0;
  DROP TABLE _sift_act, _sift_exp;
END $$;

CREATE TEMP TABLE bypass_metrics (ntags int, probes bigint, parity bool);
INSERT INTO bypass_metrics SELECT 8, * FROM pg_temp.run_bypass_case();

UPDATE dim_entities SET tags = tags[1:1];
VACUUM ANALYZE dim_entities;
INSERT INTO bypass_metrics SELECT 1, * FROM pg_temp.run_bypass_case();

SELECT
  (SELECT parity FROM bypass_metrics WHERE ntags = 8)
    AND (SELECT parity FROM bypass_metrics WHERE ntags = 1) AS bypass_parity_ok,
  (SELECT probes > 0 FROM bypass_metrics WHERE ntags = 1)
    AND (SELECT probes FROM bypass_metrics WHERE ntags = 8)::numeric
        <= (SELECT probes FROM bypass_metrics WHERE ntags = 1)::numeric * 1.05 AS probe_invariant_ok;

DROP TABLE bypass_metrics;
DROP TABLE facts, dim_entities, dim_mappings, group_members;
DROP EXTENSION pg_sift;
