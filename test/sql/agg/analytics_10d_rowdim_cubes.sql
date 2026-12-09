-- Track 10D-B: F2 Preagg Cubes for Low-Cardinality Fact Row Dimensions & astext Scalar Leaves
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';

CREATE TABLE t_10db_gm (
  group_id int NOT NULL,
  entity_id int NOT NULL,
  deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX t_10db_gm_active ON t_10db_gm (entity_id, group_id) WHERE deleted_at IS NULL;
INSERT INTO t_10db_gm VALUES (10, 1, NULL), (10, 2, NULL), (10, 3, NULL);

CREATE TABLE t_10db_facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  src_id int NOT NULL,
  seg text,
  kind text,
  cc varchar(4),
  event_date date NOT NULL,
  deleted_at timestamp,
  metrics jsonb,
  doc jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO t_10db_facts
SELECT
  g,
  1 + ((g - 1) % 4),
  1 + ((g - 1) % 5),
  CASE (g % 4) WHEN 0 THEN 'a' WHEN 1 THEN 'b' WHEN 2 THEN 'c' ELSE 'd' END,
  CASE (g % 2) WHEN 0 THEN 'k0' ELSE 'k1' END,
  CASE (g % 6) WHEN 0 THEN 'US' WHEN 1 THEN 'DE' WHEN 2 THEN 'FR' WHEN 3 THEN 'BR' WHEN 4 THEN 'JP' ELSE 'GB' END,
  make_date(2025, 1 + ((g / 4) % 4) * 3, 1 + (g * 7) % 28),
  NULL,
  jsonb_build_object(
    'overall', round((5.0 + (g % 6))::numeric, 1),
    'cat1_sub1', round((4.0 + (g % 7))::numeric, 1)
  ),
  jsonb_build_object(
    'lang', CASE (g % 5) WHEN 0 THEN 'en' WHEN 1 THEN 'es' WHEN 2 THEN 'de' WHEN 3 THEN 'fr' ELSE 'pt' END,
    'items', jsonb_build_array(
      jsonb_build_object('cat', 'c1', 'sub', 'u1', 'pol', CASE (g % 3) WHEN 0 THEN 'pos' WHEN 1 THEN 'neg' ELSE 'neu' END, 'score', (5.0 + (g % 6))::float8)
    )
  )
FROM generate_series(1, 4000) g;

VACUUM (FREEZE, ANALYZE) t_10db_gm, t_10db_facts;

SELECT CASE WHEN current_setting('sift.test_create_format1', true) = 'on' THEN 'auto'
            ELSE 'cube(src_id: id; seg: id; cc: id; doc.lang: id; distinct(doc.lang))' END AS fact_preagg,
       CASE WHEN current_setting('sift.test_create_format1', true) = 'on' THEN 'auto'
            ELSE 'cube(deleted_at: id; src_id: id; doc.lang: id)' END AS adv_preagg \gset
CREATE INDEX t_10db_facts_sift ON t_10db_facts USING sift_col
  (id, entity_id, src_id, seg, kind, cc, event_date, deleted_at, metrics, doc)
WITH (
  preagg = :'fact_preagg',
  key_order = 'entity_id, event_date',
  paths = 'metrics.* float8, doc.lang astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
  buckets = 'metrics.*: [6.0, 8.0]; doc.items[].score: [6.0, 8.0]'
);
ANALYZE t_10db_gm, t_10db_facts;

CREATE FUNCTION pg_temp.check_10db(label text, q text, want_mode text, min_preagg int)
RETURNS TABLE(test_name text, parity_ok bool, preagg_ok bool)
LANGUAGE plpgsql AS $$
DECLARE
  l text;
  n_map int := 0;
  n_two int := 0;
  n_scan int := 0;
  n_hit int := 0;
  sift_ans text;
  pg_ans text;
  is_f1 bool := coalesce(current_setting('sift.test_create_format1', true), 'off') = 'on';
BEGIN
  PERFORM set_config('sift.enable_scan', 'on', true);
  PERFORM set_config('sift.enable_agg', 'on', true);
  PERFORM set_config('sift.enable_col_scan', 'on', true);
  FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, SUMMARY OFF, TIMING OFF) ' || q LOOP
    n_map := n_map + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0);
    n_two := n_two + coalesce(substring(l from 'Pre-Aggregated Granules:\s*(\d+)')::int, 0);
    n_scan := n_scan + coalesce(substring(l from 'Granules:\s*(\d+) scanned')::int, 0);
  END LOOP;
  EXECUTE 'SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO sift_ans;
  PERFORM set_config('sift.enable_scan', 'off', true);
  PERFORM set_config('sift.enable_agg', 'off', true);
  PERFORM set_config('sift.enable_col_scan', 'off', true);
  EXECUTE 'SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO pg_ans;
  PERFORM set_config('sift.enable_scan', 'on', true);
  PERFORM set_config('sift.enable_agg', 'on', true);
  PERFORM set_config('sift.enable_col_scan', 'on', true);

  IF sift_ans IS DISTINCT FROM pg_ans THEN
    RAISE EXCEPTION '% parity mismatch:\nsift=%\npg=%', label, sift_ans, pg_ans;
  END IF;
  n_hit := CASE want_mode WHEN 'map' THEN n_map WHEN 'map_partial' THEN n_map WHEN 'two' THEN n_two WHEN 'none' THEN 0 ELSE n_map + n_two END;
  IF NOT is_f1 AND n_hit < min_preagg THEN
    RAISE EXCEPTION '% preagg count too low (%): map=% two=% scan=% min=%', label, want_mode, n_map, n_two, n_scan, min_preagg;
  END IF;
  RETURN QUERY SELECT label, true, is_f1 OR (n_hit >= min_preagg AND (want_mode <> 'map' OR n_scan = 0));
END $$;

-- Verify preagg section bounded & index clean (F2)
SELECT
  (SELECT sum(bytes) FROM sift.col_sections('t_10db_facts_sift') WHERE section = 'preagg') > 0 AS has_preagg,
  (SELECT sum(bytes) FROM sift.col_sections('t_10db_facts_sift') WHERE section = 'preagg') < pg_relation_size('t_10db_facts') AS preagg_smaller_than_heap,
  sift.col_verify('t_10db_facts_sift', true) IS NOT NULL AS verify_ok;

-- P1: map_preagg filtering by src_id (card=5, behind kind=2, seg=4)
SELECT * FROM pg_temp.check_10db('P1_map_filter_src_id', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]'))) p(period, rng)
)
SELECT split_part(k, '_', 1), nullif(split_part(k, '_', 2), ''), p.period,
       round(avg((v #>> '{}')::float8)::numeric, 6),
       count(DISTINCT f.id), count(DISTINCT f.entity_id),
       count(DISTINCT f.id) FILTER (WHERE (v #>> '{}')::float8 >= 8.0)
FROM t_10db_facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
WHERE f.deleted_at IS NULL AND f.src_id = 2
  AND f.entity_id IN (SELECT entity_id FROM t_10db_gm WHERE deleted_at IS NULL AND group_id = 10)
  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
GROUP BY 1, 2, 3
$q$, 'map', 1);

-- P2: map_preagg grouping directly by seg, src_id, and doc->>'lang'
SELECT * FROM pg_temp.check_10db('P2a_map_group_seg', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]'))) p(period, rng)
)
SELECT split_part(k, '_', 1), nullif(split_part(k, '_', 2), ''), p.period, f.seg,
       round(avg((v #>> '{}')::float8)::numeric, 6),
       count(DISTINCT f.id), count(DISTINCT f.entity_id)
FROM t_10db_facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t_10db_gm WHERE deleted_at IS NULL AND group_id = 10)
  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
GROUP BY 1, 2, 3, 4
$q$, 'map', 1);

SELECT * FROM pg_temp.check_10db('P2b_map_group_astext_lang', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]'))) p(period, rng)
)
SELECT split_part(k, '_', 1), nullif(split_part(k, '_', 2), ''), p.period, (f.doc ->> 'lang'),
       round(avg((v #>> '{}')::float8)::numeric, 6),
       count(DISTINCT f.id), count(DISTINCT f.entity_id)
FROM t_10db_facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t_10db_gm WHERE deleted_at IS NULL AND group_id = 10)
  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
GROUP BY 1, 2, 3, 4
$q$, 'map', 1);

SELECT * FROM pg_temp.check_10db('P2c_map_distinct_astext_lang', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]'))) p(period, rng)
)
SELECT split_part(k, '_', 1), nullif(split_part(k, '_', 2), ''), p.period,
       round(avg((v #>> '{}')::float8)::numeric, 6),
       count(DISTINCT (f.doc ->> 'lang')), count(DISTINCT f.entity_id)
FROM t_10db_facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t_10db_gm WHERE deleted_at IS NULL AND group_id = 10)
  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
GROUP BY 1, 2, 3
$q$, 'map', 1);

-- P3: map_preagg filtering by astext scalar leaf doc->>'lang'
SELECT * FROM pg_temp.check_10db('P3_map_filter_astext_lang', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]'))) p(period, rng)
)
SELECT split_part(k, '_', 1), nullif(split_part(k, '_', 2), ''), p.period,
       round(avg((v #>> '{}')::float8)::numeric, 6),
       count(DISTINCT f.id), count(DISTINCT f.entity_id)
FROM t_10db_facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
WHERE f.deleted_at IS NULL AND (f.doc ->> 'lang') = 'en'
  AND f.entity_id IN (SELECT entity_id FROM t_10db_gm WHERE deleted_at IS NULL AND group_id = 10)
  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
GROUP BY 1, 2, 3
$q$, 'map', 1);

-- P4: two_preagg grouping by fact row dim (src_id, seg, doc->>'lang', cc) on 0-elem-dim per-fact list cube
SELECT * FROM pg_temp.check_10db('P4a_two_group_src_id', $q$
WITH periods AS (
  SELECT * FROM (VALUES
    ('h1', daterange('2025-01-01', '2025-06-30', '[]')),
    ('h2', daterange('2025-07-01', '2025-12-31', '[]'))
  ) p(period, rng)
),
spine AS (SELECT period FROM periods),
inner_agg AS (
  SELECT f.id, f.entity_id, f.src_id, p.period,
         avg(it.score) AS score,
         count(f.id) AS items_cnt
  FROM t_10db_facts f
  JOIN periods p ON f.event_date <@ p.rng
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
  WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
    AND f.entity_id IN (SELECT entity_id FROM t_10db_gm WHERE deleted_at IS NULL AND group_id = 10)
    AND ((f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30')
      OR (f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'))
  GROUP BY f.id, f.entity_id, f.src_id, p.period
)
SELECT s.period, m.src_id, round(avg(m.score)::numeric, 6), coalesce(sum(m.items_cnt), 0),
       count(DISTINCT m.id), count(DISTINCT m.entity_id),
       count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0)
FROM spine s
LEFT JOIN inner_agg m ON m.period = s.period
GROUP BY s.period, m.src_id
$q$, 'two', 1);

SELECT * FROM pg_temp.check_10db('P4b_two_group_seg', $q$
WITH periods AS (
  SELECT * FROM (VALUES
    ('h1', daterange('2025-01-01', '2025-06-30', '[]')),
    ('h2', daterange('2025-07-01', '2025-12-31', '[]'))
  ) p(period, rng)
),
spine AS (SELECT period FROM periods),
inner_agg AS (
  SELECT f.id, f.entity_id, f.seg, p.period,
         avg(it.score) AS score,
         count(f.id) AS items_cnt
  FROM t_10db_facts f
  JOIN periods p ON f.event_date <@ p.rng
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
  WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
    AND f.entity_id IN (SELECT entity_id FROM t_10db_gm WHERE deleted_at IS NULL AND group_id = 10)
    AND ((f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30')
      OR (f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'))
  GROUP BY f.id, f.entity_id, f.seg, p.period
)
SELECT s.period, m.seg, round(avg(m.score)::numeric, 6), coalesce(sum(m.items_cnt), 0),
       count(DISTINCT m.id), count(DISTINCT m.entity_id),
       count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0)
FROM spine s
LEFT JOIN inner_agg m ON m.period = s.period
GROUP BY s.period, m.seg
$q$, 'two', 1);

SELECT * FROM pg_temp.check_10db('P4c_two_group_astext_lang', $q$
WITH periods AS (
  SELECT * FROM (VALUES
    ('h1', daterange('2025-01-01', '2025-06-30', '[]')),
    ('h2', daterange('2025-07-01', '2025-12-31', '[]'))
  ) p(period, rng)
),
spine AS (SELECT period FROM periods),
inner_agg AS (
  SELECT f.id, f.entity_id, (f.doc ->> 'lang') AS lang, p.period,
         avg(it.score) AS score,
         count(f.id) AS items_cnt
  FROM t_10db_facts f
  JOIN periods p ON f.event_date <@ p.rng
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
  WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
    AND f.entity_id IN (SELECT entity_id FROM t_10db_gm WHERE deleted_at IS NULL AND group_id = 10)
    AND ((f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30')
      OR (f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'))
  GROUP BY f.id, f.entity_id, (f.doc ->> 'lang'), p.period
)
SELECT s.period, m.lang, round(avg(m.score)::numeric, 6), coalesce(sum(m.items_cnt), 0),
       count(DISTINCT m.id), count(DISTINCT m.entity_id),
       count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0)
FROM spine s
LEFT JOIN inner_agg m ON m.period = s.period
GROUP BY s.period, m.lang
$q$, 'two', 1);

SELECT * FROM pg_temp.check_10db('P4d_two_group_cc', $q$
WITH periods AS (
  SELECT * FROM (VALUES
    ('h1', daterange('2025-01-01', '2025-06-30', '[]')),
    ('h2', daterange('2025-07-01', '2025-12-31', '[]'))
  ) p(period, rng)
),
spine AS (SELECT period FROM periods),
inner_agg AS (
  SELECT f.id, f.entity_id, f.cc, p.period,
         avg(it.score) AS score,
         count(f.id) AS items_cnt
  FROM t_10db_facts f
  JOIN periods p ON f.event_date <@ p.rng
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
  WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
    AND f.entity_id IN (SELECT entity_id FROM t_10db_gm WHERE deleted_at IS NULL AND group_id = 10)
    AND ((f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30')
      OR (f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'))
  GROUP BY f.id, f.entity_id, f.cc, p.period
)
SELECT s.period, m.cc, round(avg(m.score)::numeric, 6), coalesce(sum(m.items_cnt), 0),
       count(DISTINCT m.id), count(DISTINCT m.entity_id),
       count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0)
FROM spine s
LEFT JOIN inner_agg m ON m.period = s.period
GROUP BY s.period, m.cc
$q$, 'two', 1);

-- N1: Adversarial sparse deleted_at IS NOT NULL + JSON null vs missing key vs numeric astext
CREATE TABLE t_10db_adv (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  src_id int NOT NULL,
  seg text,
  kind text,
  cc varchar(4),
  event_date date NOT NULL,
  deleted_at timestamp,
  hi_int int NOT NULL,
  hi_text text NOT NULL,
  metrics jsonb,
  doc jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO t_10db_gm VALUES (20, 4, NULL);

INSERT INTO t_10db_adv
SELECT
  g,
  1 + ((g - 1) % 4),
  1 + ((g - 1) % 5),
  CASE (g % 4) WHEN 0 THEN 'a' WHEN 1 THEN 'b' WHEN 2 THEN 'c' ELSE 'd' END,
  CASE (g % 2) WHEN 0 THEN 'k0' ELSE 'k1' END,
  CASE (g % 6) WHEN 0 THEN 'US' WHEN 1 THEN 'DE' WHEN 2 THEN 'FR' WHEN 3 THEN 'BR' WHEN 4 THEN 'JP' ELSE 'GB' END,
  DATE '2025-01-01' + ((g * 7) % 360),
  CASE WHEN 1 + ((g - 1) % 4) = 4 AND g % 200 = 0 THEN TIMESTAMP '2026-01-01 00:00:00' ELSE NULL END,
  g % 500,
  'hi_' || (g % 500),
  jsonb_build_object('overall', round((5.0 + (g % 6))::numeric, 1)),
  CASE
    WHEN g % 300 = 1 THEN jsonb_build_object('lang', NULL::text, 'items', jsonb_build_array(jsonb_build_object('cat', 'c1', 'pol', 'pos', 'score', 7.0::float8)))
    WHEN g % 300 = 2 THEN jsonb_build_object('items', jsonb_build_array(jsonb_build_object('cat', 'c1', 'pol', 'neg', 'score', 6.0::float8)))
    WHEN 1 + ((g - 1) % 4) = 4 AND g % 200 <> 0 AND g % 300 = 0 THEN jsonb_build_object('lang', 123, 'items', jsonb_build_array(jsonb_build_object('cat', 'c1', 'pol', 'neu', 'score', 8.5::float8)))
    ELSE jsonb_build_object(
      'lang', CASE (g % 5) WHEN 0 THEN 'en' WHEN 1 THEN 'es' WHEN 2 THEN 'de' WHEN 3 THEN 'fr' ELSE 'pt' END,
      'items', jsonb_build_array(jsonb_build_object('cat', 'c1', 'pol', CASE (g % 3) WHEN 0 THEN 'pos' WHEN 1 THEN 'neg' ELSE 'neu' END, 'score', (5.0 + (g % 6))::float8))
    )
  END
FROM generate_series(1, 12288) g;

VACUUM (FREEZE, ANALYZE) t_10db_gm, t_10db_adv;

CREATE INDEX t_10db_adv_sift ON t_10db_adv USING sift_col
  (id, entity_id, src_id, seg, kind, cc, event_date, deleted_at, hi_int, hi_text, metrics, doc)
WITH (
  preagg = :'adv_preagg',
  key_order = 'entity_id, event_date',
  paths = 'metrics.* float8, doc.lang astext, doc.items[]{cat astext, pol astext, score float8}',
  buckets = 'metrics.*: [6.0, 8.0]; doc.items[].score: [6.0, 8.0]',
  scope = 'group_id: entity_id -> t_10db_gm(entity_id, group_id) using t_10db_gm_active max_multiplicity(3)'
);
ANALYZE t_10db_adv;

-- N2 check: high-card columns (>256) don't blow up preagg size, verify passes
SELECT
  (SELECT sum(bytes) FROM sift.col_sections('t_10db_adv_sift') WHERE section = 'preagg') > 0 AS adv_has_preagg,
  (SELECT sum(bytes) FROM sift.col_sections('t_10db_adv_sift') WHERE section = 'preagg') * 3 < pg_relation_size('t_10db_adv') AS adv_preagg_bounded,
  sift.col_verify('t_10db_adv_sift', true) IS NOT NULL AS adv_verify_ok;

-- N1a: clean granule 0 uses map_preagg while dirty granule 1 (deleted_at IS NOT NULL + numeric lang) falls back cleanly with diff = 0
SELECT * FROM pg_temp.check_10db('N1a_adv_map_softdel_and_lang_filter', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]'))) p(period, rng)
)
SELECT m.k, p.period,
       round(avg((m.v #>> '{}')::float8)::numeric, 6),
       count(DISTINCT f.id), count(DISTINCT f.entity_id)
FROM t_10db_adv f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
WHERE f.deleted_at IS NULL AND (f.doc ->> 'lang') = 'en'
  AND f.entity_id IN (SELECT entity_id FROM t_10db_gm WHERE deleted_at IS NULL AND group_id IN (10, 20))
  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
GROUP BY 1, 2
$q$, 'map_partial', 1);

-- N1b: GROUP BY (doc ->> 'lang') merges JSON null & missing key identically to SQL NULL, skips numeric granule cleanly
SELECT * FROM pg_temp.check_10db('N1b_adv_two_group_lang_nulls', $q$
WITH periods AS (
  SELECT * FROM (VALUES
    ('h1', daterange('2025-01-01', '2025-06-30', '[]')),
    ('h2', daterange('2025-07-01', '2025-12-31', '[]'))
  ) p(period, rng)
),
spine AS (SELECT period FROM periods),
inner_agg AS (
  SELECT f.id, f.entity_id, (f.doc ->> 'lang') AS lang, p.period,
         avg(it.score) AS score,
         count(f.id) AS items_cnt
  FROM t_10db_adv f
  JOIN periods p ON f.event_date <@ p.rng
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(cat text, pol text, score float8)
  WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
    AND f.entity_id IN (SELECT entity_id FROM t_10db_gm WHERE deleted_at IS NULL AND group_id IN (10, 20))
    AND ((f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30')
      OR (f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'))
  GROUP BY f.id, f.entity_id, (f.doc ->> 'lang'), p.period
)
SELECT s.period, m.lang, round(avg(m.score)::numeric, 6), coalesce(sum(m.items_cnt), 0),
       count(DISTINCT m.id), count(DISTINCT m.entity_id)
FROM spine s
LEFT JOIN inner_agg m ON m.period = s.period
GROUP BY s.period, m.lang
$q$, 'two', 1);

-- N1c: two_preagg with src_id + soft deletes across granules
SELECT * FROM pg_temp.check_10db('N1c_adv_two_src_id_softdel', $q$
WITH periods AS (
  SELECT * FROM (VALUES
    ('h1', daterange('2025-01-01', '2025-06-30', '[]')),
    ('h2', daterange('2025-07-01', '2025-12-31', '[]'))
  ) p(period, rng)
),
spine AS (SELECT period FROM periods),
inner_agg AS (
  SELECT f.id, f.entity_id, f.src_id, p.period,
         avg(it.score) AS score,
         count(f.id) AS items_cnt
  FROM t_10db_adv f
  JOIN periods p ON f.event_date <@ p.rng
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(cat text, pol text, score float8)
  WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
    AND f.entity_id IN (SELECT entity_id FROM t_10db_gm WHERE deleted_at IS NULL AND group_id IN (10, 20))
    AND ((f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30')
      OR (f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'))
  GROUP BY f.id, f.entity_id, f.src_id, p.period
)
SELECT s.period, m.src_id, round(avg(m.score)::numeric, 6), coalesce(sum(m.items_cnt), 0),
       count(DISTINCT m.id), count(DISTINCT m.entity_id)
FROM spine s
LEFT JOIN inner_agg m ON m.period = s.period
GROUP BY s.period, m.src_id
$q$, 'two', 1);

-- N2b: high-cardinality row dims (>256 distinct values) fall back cleanly with exact PG parity
SELECT * FROM pg_temp.check_10db('N2_high_card_fallback', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]'))) p(period, rng)
)
SELECT m.k, p.period, f.hi_text,
       round(avg((m.v #>> '{}')::float8)::numeric, 6),
       count(DISTINCT f.id)
FROM t_10db_adv f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
WHERE f.deleted_at IS NULL AND f.hi_int = 7
  AND f.entity_id IN (SELECT entity_id FROM t_10db_gm WHERE deleted_at IS NULL AND group_id IN (10, 20))
  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
GROUP BY 1, 2, 3
$q$, 'none', 0);

DROP TABLE t_10db_adv, t_10db_facts, t_10db_gm;
