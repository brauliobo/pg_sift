SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.enable_agg = on;
SET sift.test_limits = 'f2_granule_rows=2048';

CREATE TABLE t_dims (
  id int PRIMARY KEY,
  etype text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO t_dims VALUES (1, 'h1'), (2, 'h1'), (3, 'h2'), (4, 'h2');

CREATE TABLE t_group_members (
  group_id int NOT NULL,
  entity_id int NOT NULL,
  deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX t_gm_active ON t_group_members (entity_id, group_id) WHERE deleted_at IS NULL;
INSERT INTO t_group_members VALUES (10, 1, NULL), (10, 2, NULL), (10, 3, NULL), (10, 4, NULL);

CREATE TABLE t_lmap (
  etype text NOT NULL,
  src_cat text NOT NULL,
  src_sub text NOT NULL,
  mapped_cat text,
  mapped_sub text
) WITH (autovacuum_enabled = false);
CREATE INDEX t_lmap_idx ON t_lmap (etype, src_cat, src_sub);
CREATE TABLE t_facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamp,
  doc jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO t_lmap
SELECT etype, 'r' || (g % 18), 'r' || (g / 18), 'c' || (g % 18), 's' || (g / 18)
FROM (VALUES ('h1'), ('h2')) d(etype) CROSS JOIN generate_series(0, 599) g;

INSERT INTO t_facts
SELECT g + 1, 1 + g / 4096,
       CASE WHEN (g / 2048) % 2 = 0 THEN DATE '2025-01-01' ELSE DATE '2025-07-01' END,
       NULL,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', prefix || (k % 18), 'sub', suffix || (k / 18),
                            'pol', CASE WHEN g % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'score', CASE WHEN g < 8192 OR g % 47 <> 0 THEN 5 + (g / 600) % 5 END),
         jsonb_build_object('cat', prefix || (k % 18), 'sub', suffix || (k / 18), 'pol', 'pos', 'score', 7)
       )) || CASE WHEN g < 8192 THEN '{"mapped":true}'::jsonb ELSE '{}'::jsonb END
FROM generate_series(0, 16383) g
CROSS JOIN LATERAL (VALUES (g % 600,
  CASE WHEN g < 8192 THEN 'c' ELSE 'r' END,
  CASE WHEN g < 8192 THEN 's' ELSE 'r' END)) v(k, prefix, suffix);

VACUUM (FREEZE, ANALYZE) t_dims, t_group_members, t_lmap, t_facts;

CREATE INDEX t_facts_sift ON t_facts USING sift_col
  (id, entity_id, event_date, deleted_at, doc)
WITH (
  key_order = 'entity_id, event_date',
  paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
  buckets = 'doc.items[].score: [6.0, 8.0]',
  scope = 'group_id: entity_id -> t_group_members(entity_id, group_id) using t_gm_active max_multiplicity(3)'
);
ANALYZE t_facts;


SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET seq_page_cost = 10000;

CREATE FUNCTION pg_temp.check_list_cube(q text, kind text, workers int, granules int)
RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  node jsonb;
  accelerated jsonb;
  reference jsonb;
  result_sql text := 'SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM (' || q || ') r';
BEGIN
  PERFORM set_config('max_parallel_workers_per_gather', workers::text, true);
  SET LOCAL sift.enable_agg = on;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
  EXECUTE result_sql INTO accelerated;
  SET LOCAL sift.enable_agg = off;
  EXECUTE result_sql INTO reference;
  IF accelerated IS DISTINCT FROM reference OR reference IS NULL THEN
    RAISE EXCEPTION '% parity failed with % workers', kind, workers;
  END IF;
  IF granules = 0 THEN
    RETURN true;
  END IF;
  SELECT n INTO STRICT node
  FROM jsonb_path_query(plan, 'strict $.** ? (@."Custom Plan Provider" == $kind)', jsonb_build_object('kind', kind)) n;
  IF kind = 'Sift Two-Level Aggregate' THEN
    RETURN (node ->> 'Input Aggregate Count')::int = 3
      AND (node ->> 'Pre-Aggregated Granules')::int = granules;
  END IF;
  RETURN coalesce((node #>> '{Sift,Granules,Answered From Stored Aggregates}')::int = granules
    AND (node #>> '{Sift,Granules,Scanned}')::int = 0
    AND (node ->> 'Parallel Aware')::boolean = (workers > 0), false);
END $$;

CREATE TEMP TABLE list_queries (name text, kind text, granules int, q text);
INSERT INTO list_queries VALUES ('lookup', 'Sift Aggregate', 8, $q$
SELECT DISTINCT e.etype, op.cat, op.sub
FROM t_facts f JOIN t_dims e ON e.id = f.entity_id
JOIN t_group_members gm ON gm.entity_id = f.entity_id AND gm.deleted_at IS NULL AND gm.group_id = 10
CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS op(cat text, sub text, pol text, score float8)
WHERE f.deleted_at IS NULL AND op.score IS NOT NULL AND NOT jsonb_exists(f.doc, 'mapped')
  AND ((f.event_date BETWEEN '2025-01-01' AND '2025-03-31')
    OR (f.event_date BETWEEN '2025-07-01' AND '2025-09-30'))
$q$);

INSERT INTO list_queries VALUES ('category count', 'Sift Aggregate', 8, $q$
SELECT op.cat, count(*)
FROM t_facts f JOIN t_dims e ON e.id = f.entity_id
CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS op(cat text, score float8)
WHERE op.score IS NOT NULL
GROUP BY op.cat
$q$);

INSERT INTO list_queries VALUES ('mapped rollup', 'Sift Two-Level Aggregate', 16, $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.doc
  FROM t_facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN t_dims e ON e.id = f.entity_id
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
       round(avg(a.score)::numeric, 6) AS avg_s, sum(a.pos_cnt)::int AS pos_cnt, sum(a.items_cnt)::int AS items_cnt,
       coalesce(count(DISTINCT a.id), 0) AS c_id, count(DISTINCT a.entity_id) AS c_ent,
       count(DISTINCT a.id) FILTER (WHERE a.score >= 8.0) AS c_hi,
       count(DISTINCT a.id) FILTER (WHERE a.score < 6.0) AS c_lo
FROM all_dates ad
LEFT JOIN arms a ON ad.period = a.bperiod
GROUP BY a.cat, a.sub, ad.period
ORDER BY 1, 2 NULLS FIRST, 3
$q$);


-- All eight granules can serve the lookup and category count. The overall arm uses
-- eight granules and the two mapped arms each use the four mapped granules.
\pset format unaligned
SELECT name, workers, pg_temp.check_list_cube(q, kind, workers,
  CASE WHEN current_setting('sift.test_create_format1')::boolean THEN 0 ELSE granules END) AS ok
FROM list_queries CROSS JOIN (VALUES (0), (2)) p(workers)
ORDER BY name, workers;

DROP INDEX t_facts_sift;
CREATE INDEX t_facts_sift ON t_facts USING sift_col (id, entity_id, event_date, deleted_at, doc)
WITH (
  key_order = 'event_date',
  paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
  buckets = 'doc.items[].score: [6.0, 8.0]',
  scope = 'group_id: entity_id -> t_group_members(entity_id, group_id) using t_gm_active max_multiplicity(3)'
);
SELECT pg_temp.check_list_cube($q$
  SELECT DISTINCT op.cat, op.sub
  FROM t_facts f
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS op(cat text, sub text, score float8)
  WHERE op.score IS NOT NULL
$q$, 'Sift Aggregate', 0,
  CASE WHEN current_setting('sift.test_create_format1')::boolean THEN 0 ELSE 8 END) AS pair_cube_ok;

-- Date order still lets the overall arm use all eight granules, including
-- those with null scores, and the mapped arms each use four.
SELECT workers, pg_temp.check_list_cube(q, kind, workers,
  CASE WHEN current_setting('sift.test_create_format1')::boolean THEN 0 ELSE granules END) AS mapped_cube_ok
FROM list_queries CROSS JOIN (VALUES (0), (2)) p(workers)
WHERE name = 'mapped rollup'
ORDER BY workers;

DROP TABLE t_facts, t_lmap, t_dims, t_group_members;
DROP EXTENSION pg_sift_test;
RESET sift.test_limits;
