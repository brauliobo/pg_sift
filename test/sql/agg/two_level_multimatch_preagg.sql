\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.test_limits = 'f2_granule_rows=128';
SELECT current_setting('sift.test_create_format1') = 'off' AS format2 \gset

CREATE TABLE t_entities (entity_id int PRIMARY KEY, etype text NOT NULL, alt_etype text NOT NULL DEFAULT 'other');
CREATE TABLE t_groups (entity_id int NOT NULL, grp_id int);
CREATE TABLE t_lmap (id int PRIMARY KEY, etype text, cat text, sub text, mapped_cat text, mapped_sub text);
CREATE TABLE t_facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb);
CREATE INDEX t_lmap_key ON t_lmap (etype, cat, sub);

INSERT INTO t_entities VALUES (1, 'a'), (2, 'a'), (3, 'b');
INSERT INTO t_groups VALUES (1, 10), (1, 20), (2, 10), (3, 20), (3, NULL);
INSERT INTO t_lmap VALUES (1, 'a', 'x', 'a', 'mapped', 'one'), (2, 'a', 'x', 'b', 'mapped', 'two'),
                          (3, 'b', 'x', 'a', 'mapped', 'one'), (4, 'b', 'x', 'b', 'mapped', 'two');
INSERT INTO t_facts
SELECT g, 1 + g % 3, DATE '2025-01-01' + g % 59,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'x', 'sub', 'a', 'kind', 'hi', 'score', 4 + g % 6),
         jsonb_build_object('cat', 'x', 'sub', 'b', 'kind', 'lo', 'score', 5 + g % 6)))
FROM generate_series(1, 300) g;
VACUUM (FREEZE, ANALYZE) t_entities, t_groups, t_lmap, t_facts;
\if :format2
CREATE INDEX t_entities_journal ON t_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX t_lmap_journal ON t_lmap USING sift_col (id) WITH (track_changes = 'id');
SELECT $$, list_lookup = 'doc.items: entity_id -> t_entities(entity_id, etype) | t_lmap(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where mapped_cat IS NOT NULL bypass doc.mapped'$$ AS lookup \gset
\else
\set lookup ''
\endif
CREATE INDEX t_facts_col ON t_facts USING sift_col (id, entity_id, event_date, doc)
  WITH (key_order = 'entity_id, event_date',
        paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, kind astext, score float8}',
        buckets = 'doc.items[].score: [6, 8]' :lookup);

CREATE FUNCTION pg_temp.rollup(dim text, dim_join text, month_key text DEFAULT '', entities text DEFAULT 't_entities')
RETURNS text LANGUAGE sql AS $body$
SELECT format($query$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-02-01', '2025-02-28', '[]')),
                        ('prev', daterange('2025-01-01', '2025-01-31', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS NOT MATERIALIZED (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.doc%1$s, date_trunc('month', f.event_date::timestamptz)::date AS month
  FROM t_facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN %4$s e USING (entity_id)
  %2$s
  WHERE f.event_date BETWEEN '2025-01-01' AND '2025-02-28'
),
mapped_items AS NOT MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.bperiod%1$s%3$s, mi.cat, mi.sub, mi.kind, mi.score
  FROM base_facts bf
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_sub ELSE rm.mapped_sub END AS sub,
           it.kind, it.score
    FROM LATERAL (
      SELECT cat AS src_cat, sub AS src_sub, kind, score
      FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, kind text, score float8)
      WHERE it.score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT mapped_cat, mapped_sub
      FROM t_lmap
      WHERE mapped_cat IS NOT NULL
        AND t_lmap.etype = bf.etype
        AND t_lmap.cat = it.src_cat
        AND t_lmap.sub = it.src_sub
        AND NOT jsonb_exists(bf.doc, 'mapped')
      LIMIT 1
    ) rm ON true
  ) mi ON true
  WHERE mi.cat IS NOT NULL
),
arms AS (
  SELECT * FROM (
    SELECT * FROM (
      SELECT id, entity_id, bperiod%1$s%3$s, cat, sub,
             avg(score) AS score,
             count(*) FILTER (WHERE kind = 'hi') AS hi_count,
             count(*) FILTER (WHERE kind = 'lo') AS lo_count,
             count(*) AS items_cnt
      FROM mapped_items
      GROUP BY id, entity_id, bperiod%1$s%3$s, cat, sub
      UNION ALL
      (SELECT id, entity_id, bperiod%1$s%3$s, cat, NULL::text AS sub,
              avg(score) AS score,
              count(*) FILTER (WHERE kind = 'hi') AS hi_count,
             count(*) FILTER (WHERE kind = 'lo') AS lo_count,
              count(*) AS items_cnt
       FROM mapped_items
       GROUP BY id, entity_id, bperiod%1$s%3$s, cat)
    ) AS t1
    UNION ALL
    (SELECT bf.id, bf.entity_id, bf.bperiod%1$s%3$s, NULL::text AS cat, NULL::text AS sub,
            avg(it.score) AS score,
            count(*) FILTER (WHERE it.kind = 'hi') AS hi_count,
            count(*) FILTER (WHERE it.kind = 'lo') AS lo_count,
            count(*) AS items_cnt
     FROM base_facts bf
     JOIN LATERAL (
       SELECT kind, score
       FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, kind text, score float8)
       WHERE it.score IS NOT NULL
     ) it ON true
     GROUP BY bf.id, bf.entity_id, bf.bperiod%1$s%3$s)
  ) AS t1
)
SELECT a.cat, a.sub, ad.period%1$s%3$s,
       avg(a.score) AS avg_score, sum(a.hi_count) AS hi_cnt, sum(a.lo_count) AS lo_cnt,
       sum(a.items_cnt) AS a_count,
       coalesce(count(DISTINCT a.id), 0) AS c_id, count(DISTINCT a.entity_id) AS c_ent,
       100 * (count(DISTINCT a.id) FILTER (WHERE a.score >= 8.0) -
              count(DISTINCT a.id) FILTER (WHERE a.score < 6.0)) /
         nullif(count(DISTINCT a.id), 0) AS score_idx
FROM all_dates ad
LEFT JOIN arms a ON ad.period = a.bperiod
GROUP BY a.cat, a.sub, ad.period%1$s%3$s
$query$, dim, dim_join, month_key, entities);
$body$;

CREATE FUNCTION pg_temp.check_rollup(label text, q text, preagg_arms int)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  node jsonb;
  total_granules bigint;
  before_scans bigint;
  after_scans bigint;
BEGIN
  IF sift_helpers.agg_check(q, require_nonempty => true) <> 0 THEN
    RAISE EXCEPTION '% parity failed', label;
  END IF;
  IF current_setting('sift.test_create_format1') = 'on' THEN
    RETURN label || ': ok';
  END IF;
  SELECT sum(granules) INTO total_granules FROM sift.parts('t_facts_col');
  SELECT seq_scan + coalesce(idx_scan, 0) INTO before_scans FROM pg_stat_xact_user_tables WHERE relid = 't_lmap'::regclass;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
  node := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
  SELECT seq_scan + coalesce(idx_scan, 0) INTO after_scans FROM pg_stat_xact_user_tables WHERE relid = 't_lmap'::regclass;
  IF coalesce((node->>'Pre-Aggregated Granules')::int, 0) IS DISTINCT FROM preagg_arms * total_granules
      OR (preagg_arms > 0 AND ((node->>'Input Aggregate Count')::int IS DISTINCT FROM 3
          OR coalesce((node->>'Streamed Arms')::int, 0) <> 3 - preagg_arms
          OR (before_scans = after_scans) IS DISTINCT FROM (preagg_arms = 3))) THEN
    RAISE EXCEPTION '% expected % pre-aggregated arms: %', label, preagg_arms, plan;
  END IF;
  RETURN label || ': ok';
END $$;

SELECT pg_temp.check_rollup('multiple groups by month',
  pg_temp.rollup(', grp_id', 'JOIN t_groups USING (entity_id)', ', month'), 3);
SELECT $$JOIN (
  SELECT entity_id, 'base'::text AS set_name FROM t_entities WHERE entity_id <= 2
  UNION ALL
  SELECT entity_id, 'peer'::text AS set_name FROM t_entities WHERE entity_id >= 2
) AS sets USING (entity_id)$$ AS sets_join \gset
SELECT pg_temp.check_rollup('overlapping sets', pg_temp.rollup(', set_name', :'sets_join'), 3);

SELECT $$(
  SELECT 'base'::text AS set_name, etype, entity_id FROM t_entities WHERE entity_id <= 2
  UNION ALL
  SELECT 'peer'::text, etype, entity_id FROM t_entities WHERE entity_id >= 2
)$$ AS entity_sets \gset
SELECT pg_temp.check_rollup('overlapping entity sets',
  pg_temp.rollup(', set_name', '', entities => :'entity_sets'), 3);
SELECT pg_temp.check_rollup(label, pg_temp.rollup(', set_name', '', entities => replace(:'entity_sets',
    'etype, entity_id FROM t_entities WHERE entity_id >= 2', peer)), 1)
FROM (VALUES
  (1, 'constant type in peer set', '''other''::text, entity_id FROM t_entities WHERE entity_id >= 2'),
  (2, 'different column in peer set', 'alt_etype, entity_id FROM t_entities WHERE entity_id >= 2'),
  (3, 'expression in peer set', 'coalesce(nullif(etype, ''a''), ''other''), entity_id FROM t_entities WHERE entity_id >= 2'),
  (4, 'different relation in peer set', 'etype, id FROM t_lmap WHERE id >= 2'),
  (5, 'nullable entity in peer set', 'e.etype, e.entity_id FROM (VALUES (2), (3)) ids(id)
      LEFT JOIN t_entities e ON e.entity_id = ids.id AND ids.id = 3')
) cases(n, label, peer)
ORDER BY n;

BEGIN;
SET LOCAL enable_sort = off;
SET LOCAL enable_seqscan = off;
CREATE INDEX t_entities_cover ON t_entities (entity_id, etype);
SELECT $$(
  SELECT * FROM (
    (SELECT 'base'::text AS set_name, etype, entity_id FROM t_entities WHERE entity_id <= 2 ORDER BY entity_id)
    UNION ALL
    (SELECT 'peer'::text, etype, entity_id FROM t_entities WHERE entity_id >= 2 ORDER BY entity_id)
  ) s ORDER BY entity_id
)$$ AS ordered_sets \gset
SELECT pg_temp.check_rollup('ordered entity sets',
  pg_temp.rollup(', set_name', '', entities => :'ordered_sets'), 3);
ROLLBACK;

BEGIN;
INSERT INTO t_groups SELECT 2, g FROM generate_series(30, 96) g;
SELECT pg_temp.check_rollup('groups and sets',
  pg_temp.rollup(', grp_id, set_name', 'JOIN t_groups USING (entity_id) ' || :'sets_join'), 3);
ROLLBACK;

SELECT pg_temp.check_rollup('ungrouped dimension',
  pg_temp.rollup('', 'JOIN t_groups USING (entity_id)'), 0);
BEGIN;
INSERT INTO t_groups VALUES (3, NULL);
SELECT pg_temp.check_rollup('duplicate null group membership',
  pg_temp.rollup(', grp_id', 'JOIN t_groups USING (entity_id)', ', month'), 0);
ROLLBACK;
INSERT INTO t_groups VALUES (1, 10);
SELECT pg_temp.check_rollup('duplicate group membership',
  pg_temp.rollup(', grp_id', 'JOIN t_groups USING (entity_id)', ', month'), 0);

DROP TABLE t_facts, t_lmap, t_groups, t_entities;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
