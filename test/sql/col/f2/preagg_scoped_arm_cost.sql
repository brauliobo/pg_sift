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
SET sift.test_limits = 'f2_granule_rows=128';

CREATE TABLE entities (entity_id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE members_a (group_id int NOT NULL, entity_id int NOT NULL, deleted_at timestamp);
CREATE TABLE members_b (group_id int NOT NULL, entity_id int NOT NULL, deleted_at timestamp);
CREATE UNIQUE INDEX members_a_active ON members_a (entity_id, group_id) WHERE deleted_at IS NULL;
CREATE TABLE dim_map (
  id int PRIMARY KEY, kind text, k1 text, k2 text, mk1 text, mk2 text, scope_ids int[]
);
CREATE TABLE facts (
  id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, deleted_at timestamp,
  doc jsonb NOT NULL
);
CREATE INDEX facts_entity_date_btree ON facts (entity_id, event_date) WHERE deleted_at IS NULL;
CREATE INDEX entities_journal ON entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX dim_map_journal ON dim_map USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_map_key ON dim_map (kind, k1, k2);

INSERT INTO entities SELECT g, CASE WHEN g % 2 = 0 THEN 'a' ELSE 'b' END FROM generate_series(1, 200) g;
INSERT INTO members_a SELECT 10, g, NULL FROM generate_series(1, 100) g;
INSERT INTO members_b SELECT 10, g, NULL FROM generate_series(101, 111) g;
INSERT INTO dim_map VALUES
  (1, 'a', 'x', 'p', 'm_comb', 'm_same', NULL),
  (2, 'a', 'y', 'q', 'm_comb', 'm_same', '{}'),
  (3, 'b', 'x', 'p', 'm_alt', 'm_same', '{}'),
  (4, 'b', 'y', 'q', 'm_comb', 'm_same', '{}');

INSERT INTO facts
SELECT g,
       1 + (g % 200),
       DATE '2025-01-01' + ((g % 180))::int,
       NULL,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('k1', 'x', 'k2', 'p', 'tag', 't1', 'val', 10),
         jsonb_build_object('k1', 'y', 'k2', 'q', 'tag', 't2', 'val', 8)))
FROM generate_series(1, 2400) g;

VACUUM (FREEZE, ANALYZE) entities, members_a, members_b, dim_map, facts;

SELECT $$entity_id -> entities(entity_id, kind) | dim_map(kind, k1=k1, k2=k2) -> (mk1, mk2) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mk1 IS NOT NULL bypass doc.mapped$$ AS lookup \gset
CREATE INDEX facts_col ON facts USING sift_col
  (id, entity_id, event_date, deleted_at, doc)
WITH (key_order = 'entity_id, event_date',
      paths = 'doc.mapped astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
      preagg = 'off',
      scope = 'group_id: entity_id -> members_a(entity_id, group_id) using members_a_active max_multiplicity(3)');

CREATE INDEX facts_day_preagg ON facts USING sift_preagg(entity_id, event_date)
WITH (unnest = 'doc.items', dims = 'mk1, mk2',
      measures = 'avg(val), count(val), per_fact',
      element_enum = 'tag', granularity = 'granule', list_lookup = :'lookup') WHERE deleted_at IS NULL;

CREATE INDEX facts_month_preagg ON facts USING sift_preagg(entity_id, date_trunc('month', event_date::timestamp))
WITH (unnest = 'doc.items', dims = 'mk1, mk2',
      measures = 'avg(val), count(val), per_fact',
      element_enum = 'tag', granularity = 'part', list_lookup = :'lookup') WHERE deleted_at IS NULL;

CREATE FUNCTION pg_temp.scoped_arms_sql(d1_lo date, d1_hi date, d2_lo date, d2_hi date) RETURNS text LANGUAGE sql AS $body$
SELECT format($q$
WITH scope_entities AS MATERIALIZED (
  SELECT e.entity_id, e.kind
  FROM entities e
  WHERE e.entity_id IN (
    SELECT entity_id FROM members_a WHERE deleted_at IS NULL AND group_id = 10
    UNION
    SELECT entity_id FROM members_b WHERE deleted_at IS NULL AND group_id = 10
  )
),
periods AS (
  SELECT 'p1' AS bperiod, %L::date AS lo, %L::date AS hi
  UNION ALL
  SELECT 'p2' AS bperiod, %L::date AS lo, %L::date AS hi
),
mapped_items AS (
  SELECT f.id, f.entity_id, p.bperiod, mi.mk1, mi.mk2, mi.tag, mi.val
  FROM scope_entities se
  JOIN facts f ON f.entity_id = se.entity_id AND f.deleted_at IS NULL
  JOIN periods p ON f.event_date BETWEEN p.lo AND p.hi
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_k1 ELSE rm.mk1 END AS mk1,
           CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_k2 ELSE rm.mk2 END AS mk2,
           it.tag, it.val
    FROM LATERAL (
      SELECT k1 AS src_k1, k2 AS src_k2, tag, val
      FROM jsonb_to_recordset(f.doc -> 'items') AS it(k1 text, k2 text, tag text, val float8)
      WHERE it.val IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT mk1, mk2
      FROM dim_map
      WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mk1 IS NOT NULL
        AND dim_map.kind = se.kind
        AND dim_map.k1 = it.src_k1
        AND dim_map.k2 = it.src_k2
        AND NOT jsonb_exists(f.doc, 'mapped')
      LIMIT 1
    ) rm ON true
  ) mi ON true
  WHERE mi.mk1 IS NOT NULL
),
arms AS (
  SELECT id, entity_id, bperiod, mk1, mk2, avg(val) AS v, count(*) FILTER (WHERE tag = 't1') AS t1_cnt
  FROM mapped_items GROUP BY 1, 2, 3, 4, 5
  UNION ALL
  SELECT id, entity_id, bperiod, mk1, NULL::text AS mk2, avg(val), count(*) FILTER (WHERE tag = 't1')
  FROM mapped_items GROUP BY 1, 2, 3, 4
  UNION ALL
  SELECT id, entity_id, bperiod, NULL::text AS mk1, NULL::text AS mk2, avg(val), count(*) FILTER (WHERE tag = 't1')
  FROM mapped_items GROUP BY 1, 2, 3
)
SELECT a.mk1, a.mk2, a.bperiod, round(avg(a.v)::numeric, 6) AS avg_val, sum(a.t1_cnt) AS t1_sum,
       count(DISTINCT a.id) AS fact_cnt
FROM arms a
GROUP BY 1, 2, 3
ORDER BY 1, 2, 3
$q$, d1_lo, d1_hi, d2_lo, d2_hi);
$body$;

CREATE FUNCTION pg_temp.check_scoped_arms(q text, expect_three_stored bool,
                                          OUT picked_sift bool, OUT parity_ok bool, OUT stored_arms int)
LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  pre jsonb;
  diff_on_off int;
  diff_off_on int;
BEGIN
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
  pre := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
  picked_sift := pre IS NOT NULL;
  stored_arms := coalesce((pre->>'Stored Preaggregate Arms')::int, 0);
  EXECUTE 'CREATE TEMP TABLE tmp_sift_on AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE tmp_sift_off AS ' || q;
  SET LOCAL sift.enable_agg = on;
  SELECT count(*) INTO diff_on_off FROM (SELECT * FROM tmp_sift_on EXCEPT ALL SELECT * FROM tmp_sift_off) d;
  SELECT count(*) INTO diff_off_on FROM (SELECT * FROM tmp_sift_off EXCEPT ALL SELECT * FROM tmp_sift_on) d;
  parity_ok := (diff_on_off = 0 AND diff_off_on = 0);
  IF NOT parity_ok THEN
    RAISE EXCEPTION 'parity failed: on-off=% off-on=%', diff_on_off, diff_off_on;
  END IF;
  DROP TABLE tmp_sift_on, tmp_sift_off;
  IF expect_three_stored AND stored_arms <> 2 THEN
    RAISE EXCEPTION 'expected 2 stored arms, got %', stored_arms;
  END IF;
END $$;

-- Full calendar months: sift picked, parity holds, 2 stored arms (NULL,NULL falls back for exact count(DISTINCT id))
SELECT pg_temp.scoped_arms_sql('2025-04-01', '2025-05-31', '2025-01-01', '2025-02-28') AS q_full \gset
SELECT picked_sift, parity_ok, stored_arms FROM pg_temp.check_scoped_arms(:'q_full', true);

-- Mid-month windows: sift picked, parity holds, 2 stored day arms
SELECT pg_temp.scoped_arms_sql('2025-04-10', '2025-04-25', '2025-01-10', '2025-01-25') AS q_mid \gset
SELECT picked_sift, parity_ok, stored_arms FROM pg_temp.check_scoped_arms(:'q_mid', true);

DROP TABLE facts, dim_map, members_a, members_b, entities;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift CASCADE;
