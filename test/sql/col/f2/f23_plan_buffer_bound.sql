\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.enable_agg = on;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE entities (entity_id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE entity_groups (
  id serial PRIMARY KEY, group_id int NOT NULL, entity_id int NOT NULL, deleted_at timestamptz
);
CREATE UNIQUE INDEX entity_groups_active ON entity_groups (entity_id, group_id) WHERE deleted_at IS NULL;
CREATE TABLE code_lookup (
  id int PRIMARY KEY, kind text, label text, sublabel text, mapped_label text, mapped_sublabel text
);
CREATE TABLE facts (
  id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL,
  deleted_at timestamp, tags text, scores jsonb, payload jsonb
);

CREATE INDEX entities_journal ON entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX code_lookup_journal ON code_lookup USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX code_lookup_key ON code_lookup (kind, label, sublabel);

INSERT INTO entities
SELECT g, CASE WHEN g % 2 = 0 THEN 'a' ELSE 'b' END
FROM generate_series(1, 64) g;

INSERT INTO entity_groups (group_id, entity_id)
SELECT 1 + (g - 1) / 8, g
FROM generate_series(1, 64) g;

INSERT INTO code_lookup VALUES
  (1, 'a', 'x', 'a', 'mapped_x', 'one'),
  (2, 'a', 'x', 'b', 'mapped_x', 'two'),
  (3, 'b', 'x', 'a', 'mapped_x', 'one'),
  (4, 'b', 'x', 'b', 'mapped_x', 'two');

-- Scale 1: 16 entities, 4,096 facts across multiple weekly parts
INSERT INTO facts
SELECT g, 1 + ((g - 1) % 16), DATE '2025-01-01' + ((g / 16) % 180), NULL,
       't' || (g % 5),
       jsonb_build_object('overall', 4 + (g % 6)),
       CASE WHEN g % 7 = 0 THEN '{"mapped":"yes"}'::jsonb ELSE '{}'::jsonb END ||
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('label', 'x', 'sublabel', 'a', 'kind', 'hi', 'score', 4 + (g % 6)),
         jsonb_build_object('label', 'x', 'sublabel', 'b', 'kind', 'lo', 'score', 5 + (g % 6))))
FROM generate_series(1, 4096) g;

VACUUM (FREEZE, ANALYZE) entities, entity_groups, code_lookup, facts;

CREATE INDEX facts_bt ON facts (entity_id, event_date);
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, deleted_at, tags, scores, payload)
WITH (key_order = 'entity_id, event_date',
      time_slice = '1 week',
      paths = 'scores.* float8, payload.mapped astext, payload.items[]{label astext, sublabel astext, kind astext, score float8}',
      preagg = 'off');

CREATE INDEX facts_items_preagg ON facts
  USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
WITH (unnest = 'payload.items', dims = 'mapped_label, mapped_sublabel',
      measures = 'avg(score), count(score), buckets(score, 6, 8), per_fact',
      element_enum = 'kind', granularity = 'granule',
      list_lookup = 'entity_id -> entities(entity_id, kind) | code_lookup(kind, label=label, sublabel=sublabel) -> (mapped_label, mapped_sublabel) where mapped_label IS NOT NULL bypass payload.mapped')
WHERE deleted_at IS NULL;

CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, event_date)
WITH (base = 'facts_col', pairs = 'entity_groups(entity_id, group_id) using entity_groups_active',
      dims = 'tags', measures = 'scores.*: [6, 8]', refresh = 'manual')
WHERE deleted_at IS NULL;

VACUUM (FREEZE, ANALYZE) facts;

CREATE FUNCTION pg_temp.rollup_query(entity_filter text) RETURNS text LANGUAGE sql AS $body$
SELECT format($query$
WITH buckets AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-02-01', '2025-02-28', '[]')),
                        ('prev', daterange('2025-01-01', '2025-01-31', '[]'))) b(bucket, rng)
),
base_facts AS NOT MATERIALIZED (
  SELECT f.id, f.entity_id, b.bucket, e.kind, f.payload
  FROM facts f
  JOIN buckets b ON f.event_date <@ b.rng
  JOIN entities e ON e.entity_id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND %s
    AND f.event_date BETWEEN '2025-01-01' AND '2025-02-28'
),
mapped_items AS NOT MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.bucket, mi.label, mi.sublabel, mi.kind, mi.score
  FROM base_facts bf
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(bf.payload, 'mapped') THEN it.src_label ELSE rm.mapped_label END AS label,
           CASE WHEN jsonb_exists(bf.payload, 'mapped') THEN it.src_sublabel ELSE rm.mapped_sublabel END AS sublabel,
           it.kind, it.score
    FROM LATERAL (
      SELECT label AS src_label, sublabel AS src_sublabel, kind, score
      FROM jsonb_to_recordset(bf.payload -> 'items') AS it(label text, sublabel text, kind text, score float8)
      WHERE it.score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT mapped_label, mapped_sublabel
      FROM code_lookup
      WHERE mapped_label IS NOT NULL
        AND code_lookup.kind = bf.kind
        AND code_lookup.label = it.src_label
        AND code_lookup.sublabel = it.src_sublabel
        AND NOT jsonb_exists(bf.payload, 'mapped')
      LIMIT 1
    ) rm ON true
  ) mi ON true
  WHERE mi.label IS NOT NULL
),
arms AS (
  SELECT id, entity_id, bucket, label, sublabel,
         avg(score) AS score,
         count(*) FILTER (WHERE kind = 'hi') AS hi_cnt,
         count(*) FILTER (WHERE kind = 'lo') AS lo_cnt,
         count(*) AS items_cnt
  FROM mapped_items
  GROUP BY id, entity_id, bucket, label, sublabel
  UNION ALL
  SELECT id, entity_id, bucket, label, NULL::text AS sublabel,
         avg(score) AS score,
         count(*) FILTER (WHERE kind = 'hi') AS hi_cnt,
         count(*) FILTER (WHERE kind = 'lo') AS lo_cnt,
         count(*) AS items_cnt
  FROM mapped_items
  GROUP BY id, entity_id, bucket, label
  UNION ALL
  SELECT id, entity_id, bucket, NULL::text AS label, NULL::text AS sublabel,
         avg(score) AS score,
         count(*) FILTER (WHERE kind = 'hi') AS hi_cnt,
         count(*) FILTER (WHERE kind = 'lo') AS lo_cnt,
         count(*) AS items_cnt
  FROM mapped_items
  GROUP BY id, entity_id, bucket
)
SELECT bucket, label, sublabel,
       round(avg(score)::numeric, 4) AS avg_score,
       count(*) AS fact_cnt,
       sum(hi_cnt) AS hi_total,
       sum(lo_cnt) AS lo_total,
       sum(items_cnt) AS items_total
FROM arms
GROUP BY bucket, label, sublabel
ORDER BY bucket, label NULLS LAST, sublabel NULLS LAST
$query$, entity_filter);
$body$;

CREATE FUNCTION pg_temp.scope_query(gid int) RETURNS text LANGUAGE sql AS $body$
SELECT format($query$
SELECT eg.group_id, f.tags, count(*) AS cnt,
       round(avg((f.scores ->> 'overall')::float8)::numeric, 4) AS avg_score
FROM facts f
JOIN entity_groups eg ON eg.entity_id = f.entity_id AND eg.deleted_at IS NULL
WHERE f.deleted_at IS NULL
  AND eg.group_id = %s
  AND f.event_date BETWEEN '2025-01-01' AND '2025-02-28'
GROUP BY eg.group_id, f.tags
$query$, gid);
$body$;

CREATE FUNCTION pg_temp.measure_plan(
  q text,
  OUT provider text,
  OUT plan_bufs bigint
) LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
BEGIN
  EXECUTE 'EXPLAIN (BUFFERS, FORMAT JSON) ' || q INTO plan;
  provider := coalesce(plan->0->'Plan'->>'Custom Plan Provider', plan->0->'Plan'->>'Node Type');
  plan_bufs := coalesce((plan->0->'Planning'->>'Shared Hit Blocks')::bigint, 0)
             + coalesce((plan->0->'Planning'->>'Shared Read Blocks')::bigint, 0);
END $$;

CREATE FUNCTION pg_temp.check_parity(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
  diff bigint;
BEGIN
  EXECUTE 'CREATE TEMP TABLE pg_temp.r_sift ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE pg_temp.r_pg ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = on;
  SELECT count(*) INTO diff FROM (
    (SELECT * FROM pg_temp.r_sift EXCEPT ALL SELECT * FROM pg_temp.r_pg)
    UNION ALL
    (SELECT * FROM pg_temp.r_pg EXCEPT ALL SELECT * FROM pg_temp.r_sift)
  ) d;
  DROP TABLE pg_temp.r_sift, pg_temp.r_pg;
  RETURN diff;
END $$;

-- Scale 1 (4,096 facts, 16 entities): warm PG catalogs via enable_agg=off, then measure cold/warm sift plans
SET sift.enable_agg = off;
SELECT pg_temp.measure_plan(pg_temp.rollup_query('f.entity_id = 1')) IS NOT NULL AS pg_warm_rollup,
       pg_temp.measure_plan(pg_temp.scope_query(1)) IS NOT NULL AS pg_warm_scope;
SET sift.enable_agg = on;

SELECT provider AS p4k_provider, plan_bufs AS p4k_cold
FROM pg_temp.measure_plan(pg_temp.rollup_query('f.entity_id = 1')) \gset
SELECT plan_bufs AS p4k_warm
FROM pg_temp.measure_plan(pg_temp.rollup_query('f.entity_id = 1')) \gset

SELECT provider AS sc4k_provider, plan_bufs AS sc4k_cold
FROM pg_temp.measure_plan(pg_temp.scope_query(1)) \gset
SELECT plan_bufs AS sc4k_warm
FROM pg_temp.measure_plan(pg_temp.scope_query(1)) \gset

SELECT :'p4k_provider' = 'Sift Two-Level Aggregate' AS s4k_two_level,
       (current_setting('debug_assertions') = 'on' OR :p4k_cold <= 256) AS s4k_cold_ok,
       (:p4k_warm <= :p4k_cold AND (current_setting('debug_assertions') = 'on' OR :p4k_warm <= 32)) AS s4k_warm_cached,
       :'sc4k_provider' = 'Sift Scope Summary' AS s4k_scope_plan,
       (current_setting('debug_assertions') = 'on' OR :sc4k_cold <= 256) AS s4k_scope_cold_ok,
       (:sc4k_warm <= :sc4k_cold AND (current_setting('debug_assertions') = 'on' OR :sc4k_warm <= 32)) AS s4k_scope_warm_cached,
       pg_temp.check_parity(pg_temp.rollup_query('f.entity_id = 1')) = 0 AS s4k_rollup_parity,
       pg_temp.check_parity(pg_temp.scope_query(1)) = 0 AS s4k_scope_parity;

-- Scale 2 (16,384 facts, 64 entities): 4x facts across multiple parts
INSERT INTO facts
SELECT 4096 + g, 17 + ((g - 1) % 48), DATE '2025-01-01' + ((g / 48) % 180), NULL,
       't' || (g % 5),
       jsonb_build_object('overall', 4 + (g % 6)),
       CASE WHEN g % 7 = 0 THEN '{"mapped":"yes"}'::jsonb ELSE '{}'::jsonb END ||
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('label', 'x', 'sublabel', 'a', 'kind', 'hi', 'score', 4 + (g % 6)),
         jsonb_build_object('label', 'x', 'sublabel', 'b', 'kind', 'lo', 'score', 5 + (g % 6))))
FROM generate_series(1, 12288) g;

VACUUM (FREEZE, ANALYZE) facts;
DO $$
BEGIN
  PERFORM sift.maintain('facts_col');
  PERFORM sift.maintain('facts_items_preagg');
END $$;
REINDEX INDEX facts_scope;

-- Cold plan after manifest advance + warm repeated plan in same backend
SELECT provider AS p16k_provider, plan_bufs AS p16k_cold
FROM pg_temp.measure_plan(pg_temp.rollup_query('f.entity_id = 1')) \gset
SELECT plan_bufs AS p16k_warm
FROM pg_temp.measure_plan(pg_temp.rollup_query('f.entity_id = 1')) \gset

SELECT provider AS sc16k_provider, plan_bufs AS sc16k_cold
FROM pg_temp.measure_plan(pg_temp.scope_query(1)) \gset
SELECT plan_bufs AS sc16k_warm
FROM pg_temp.measure_plan(pg_temp.scope_query(1)) \gset

SELECT :'p16k_provider' = 'Sift Two-Level Aggregate' AS s16k_two_level,
       (current_setting('debug_assertions') = 'on' OR :p16k_cold <= 256) AS s16k_cold_ok,
       (current_setting('debug_assertions') = 'on' OR :p16k_cold <= ceil(greatest(:p4k_cold, 1) * 1.25)) AS plan_growth_ok,
       (:p16k_warm <= :p16k_cold AND (current_setting('debug_assertions') = 'on' OR :p16k_warm <= 32)) AS s16k_warm_cached,
       :'sc16k_provider' = 'Sift Scope Summary' AS s16k_scope_plan,
       (current_setting('debug_assertions') = 'on' OR :sc16k_cold <= 256) AS s16k_scope_cold_ok,
       (:sc16k_warm <= :sc16k_cold AND (current_setting('debug_assertions') = 'on' OR :sc16k_warm <= 32)) AS s16k_scope_warm_cached,
       pg_temp.check_parity(pg_temp.rollup_query('f.entity_id = 1')) = 0 AS s16k_rollup_parity,
       pg_temp.check_parity(pg_temp.scope_query(1)) = 0 AS s16k_scope_parity;

DROP TABLE facts, entity_groups, entities, code_lookup;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift CASCADE;
