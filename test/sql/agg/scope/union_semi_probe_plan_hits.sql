-- Warm planning of a 2-period UNION ALL query with single-column UNION
-- semi-join subqueries must not sequentially scan pg_class in
-- find_matching_scope() and must invalidate its cached sift_scope index list
-- when a scope index is created or dropped.
SET sift.test_create_format1 = off;
\pset format unaligned
SET client_min_messages = warning;
SET sift.progress_notices = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;

CREATE SCHEMA union_semi_probe_plan_hits;
SET search_path TO union_semi_probe_plan_hits, public;

CREATE TABLE ents (id int PRIMARY KEY, kind text NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE mem1 (k1 int NOT NULL, ent_id int NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE mem2 (k2 int NOT NULL, ent_id int NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE facts (
  id bigint PRIMARY KEY,
  ent_id int NOT NULL,
  d date NOT NULL,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO ents SELECT e, 'k' || (e % 3) FROM generate_series(1, 500) e;
INSERT INTO mem1 SELECT 1, e FROM generate_series(1, 400) e;
INSERT INTO mem1 SELECT 2, e FROM generate_series(401, 430) e;
CREATE UNIQUE INDEX mem1_pk ON mem1 (ent_id, k1);
CREATE INDEX mem1_k1 ON mem1 (k1, ent_id);

INSERT INTO mem2 SELECT 1, e FROM generate_series(1, 10) e;
INSERT INTO mem2 SELECT g, 1 + ((g * 19 + j * 7) % 500)
FROM generate_series(2, 40) g, generate_series(1, 8) j
ON CONFLICT DO NOTHING;
CREATE UNIQUE INDEX mem2_pk ON mem2 (ent_id, k2);
CREATE INDEX mem2_k2 ON mem2 (k2, ent_id);

INSERT INTO facts
SELECT i::bigint,
       1 + ((i - 1) % 500),
       date '2024-01-01' + ((i * 17) % 730),
       jsonb_build_object('m', jsonb_build_object('k1', (5 + i % 5)::float8, 'k2', (6 + i % 4)::float8))
FROM generate_series(1, 6000) i;

CREATE INDEX by_day ON facts (ent_id, d);
CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, d, doc)
  WITH (key_order = 'd, ent_id', paths = 'doc.m float8', preagg = 'off');
CREATE INDEX scope_a ON facts USING sift_scope (ent_id, d)
  WITH (base = col_idx, pairs = 'mem1(ent_id, k1)', refresh = 'manual');
CREATE INDEX scope_b ON facts USING sift_scope (ent_id, d)
  WITH (base = col_idx, pairs = 'mem2(ent_id, k2)', refresh = 'manual');

-- Pad pg_class so repeated full sequential scans would be unmistakably visible.
DO $$
BEGIN
  FOR i IN 1..120 LOOP
    EXECUTE format('CREATE TABLE pad_%s (id int) WITH (autovacuum_enabled = false)', i);
  END LOOP;
END $$;

ANALYZE ents, mem1, mem2, facts;

\set q 'WITH periods AS (SELECT * FROM (VALUES (''cur'', daterange(''2025-01-01'',''2025-01-31'',''[]'')), (''prev'', daterange(''2024-01-01'',''2024-01-31'',''[]''))) AS p(period, rng)), base_f AS NOT MATERIALIZED (SELECT f.id, f.ent_id, f.doc->''m'' AS m, ''cur''::text AS period FROM facts f WHERE f.d >= date ''2025-01-01'' AND f.d <= date ''2025-01-31'' AND f.ent_id IN (SELECT m1.ent_id FROM mem1 m1 WHERE m1.k1 = 1 UNION SELECT m1.ent_id FROM mem1 m1 WHERE m1.k1 = 2) AND f.ent_id IN (SELECT m2.ent_id FROM mem2 m2 WHERE m2.k2 = 1) UNION ALL SELECT f.id, f.ent_id, f.doc->''m'' AS m, ''prev''::text AS period FROM facts f WHERE f.d >= date ''2024-01-01'' AND f.d <= date ''2024-01-31'' AND f.ent_id IN (SELECT m1.ent_id FROM mem1 m1 WHERE m1.k1 = 1 UNION SELECT m1.ent_id FROM mem1 m1 WHERE m1.k1 = 2) AND f.ent_id IN (SELECT m2.ent_id FROM mem2 m2 WHERE m2.k2 = 1)), parsed AS (SELECT f.id, f.ent_id, f.period, r.key AS cat, (r.value #>> ''{}'')::float8 AS val FROM base_f f CROSS JOIN LATERAL jsonb_each(f.m) AS r(key, value)) SELECT p.period, agg.cat, round(agg.avg_v::numeric, 6) AS avg_v, agg.cnt FROM periods p LEFT JOIN (SELECT period, cat, avg(val) AS avg_v, count(DISTINCT id) AS cnt FROM parsed GROUP BY period, cat) agg ON agg.period = p.period ORDER BY p.period, agg.cat'

-- 1) Warm relcache & shared buffers and verify bidirectional parity
CREATE TEMP TABLE _res_on AS :q;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE _res_off AS :q;

DO $$
DECLARE
  d1 int;
  d2 int;
BEGIN
  SELECT count(*) INTO d1 FROM (SELECT * FROM _res_on EXCEPT ALL SELECT * FROM _res_off) x;
  SELECT count(*) INTO d2 FROM (SELECT * FROM _res_off EXCEPT ALL SELECT * FROM _res_on) x;
  IF d1 <> 0 OR d2 <> 0 THEN
    RAISE EXCEPTION 'parity mismatch: on-off=%, off-on=%', d1, d2;
  END IF;
END $$;

-- 2) Warm PG-only (Sift OFF) planning buffers
EXPLAIN (FORMAT JSON, BUFFERS, COSTS) :q \g /dev/null
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_stat_reset() \g /dev/null

CREATE TEMP TABLE _m (
  off_hit int,
  off_pgclass int,
  on_hit int,
  on_pgclass int
);
INSERT INTO _m DEFAULT VALUES;

DO $$
DECLARE
  j jsonb;
BEGIN
  EXECUTE 'EXPLAIN (FORMAT JSON, BUFFERS, COSTS) ' || $q$
    WITH periods AS (
      SELECT * FROM (VALUES ('cur', daterange('2025-01-01','2025-01-31','[]')), ('prev', daterange('2024-01-01','2024-01-31','[]'))) AS p(period, rng)
    ),
    base_f AS NOT MATERIALIZED (
      SELECT f.id, f.ent_id, f.doc->'m' AS m, 'cur'::text AS period
      FROM facts f
      WHERE f.d >= date '2025-01-01' AND f.d <= date '2025-01-31'
        AND f.ent_id IN (SELECT m1.ent_id FROM mem1 m1 WHERE m1.k1 = 1 UNION SELECT m1.ent_id FROM mem1 m1 WHERE m1.k1 = 2)
        AND f.ent_id IN (SELECT m2.ent_id FROM mem2 m2 WHERE m2.k2 = 1)
      UNION ALL
      SELECT f.id, f.ent_id, f.doc->'m' AS m, 'prev'::text AS period
      FROM facts f
      WHERE f.d >= date '2024-01-01' AND f.d <= date '2024-01-31'
        AND f.ent_id IN (SELECT m1.ent_id FROM mem1 m1 WHERE m1.k1 = 1 UNION SELECT m1.ent_id FROM mem1 m1 WHERE m1.k1 = 2)
        AND f.ent_id IN (SELECT m2.ent_id FROM mem2 m2 WHERE m2.k2 = 1)
    ),
    parsed AS (
      SELECT f.id, f.ent_id, f.period, r.key AS cat, (r.value #>> '{}')::float8 AS val
      FROM base_f f CROSS JOIN LATERAL jsonb_each(f.m) AS r(key, value)
    )
    SELECT p.period, agg.cat, round(agg.avg_v::numeric, 6) AS avg_v, agg.cnt
    FROM periods p
    LEFT JOIN (SELECT period, cat, avg(val) AS avg_v, count(DISTINCT id) AS cnt FROM parsed GROUP BY period, cat) agg
      ON agg.period = p.period
    ORDER BY p.period, agg.cat
  $q$ INTO j;
  UPDATE _m SET off_hit = COALESCE((j->0->'Planning'->>'Shared Hit Blocks')::int, 0);
END $$;

SELECT pg_stat_force_next_flush() \g /dev/null
UPDATE _m SET off_pgclass = COALESCE((SELECT heap_blks_hit::int FROM pg_statio_all_tables WHERE schemaname = 'pg_catalog' AND relname = 'pg_class'), 0);

-- 3) Warm Sift ON planning buffers
SET sift.enable_agg = on;
SET sift.enable_scan = on;
EXPLAIN (FORMAT JSON, BUFFERS, COSTS) :q \g /dev/null
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_stat_reset() \g /dev/null

DO $$
DECLARE
  j jsonb;
BEGIN
  EXECUTE 'EXPLAIN (FORMAT JSON, BUFFERS, COSTS) ' || $q$
    WITH periods AS (
      SELECT * FROM (VALUES ('cur', daterange('2025-01-01','2025-01-31','[]')), ('prev', daterange('2024-01-01','2024-01-31','[]'))) AS p(period, rng)
    ),
    base_f AS NOT MATERIALIZED (
      SELECT f.id, f.ent_id, f.doc->'m' AS m, 'cur'::text AS period
      FROM facts f
      WHERE f.d >= date '2025-01-01' AND f.d <= date '2025-01-31'
        AND f.ent_id IN (SELECT m1.ent_id FROM mem1 m1 WHERE m1.k1 = 1 UNION SELECT m1.ent_id FROM mem1 m1 WHERE m1.k1 = 2)
        AND f.ent_id IN (SELECT m2.ent_id FROM mem2 m2 WHERE m2.k2 = 1)
      UNION ALL
      SELECT f.id, f.ent_id, f.doc->'m' AS m, 'prev'::text AS period
      FROM facts f
      WHERE f.d >= date '2024-01-01' AND f.d <= date '2024-01-31'
        AND f.ent_id IN (SELECT m1.ent_id FROM mem1 m1 WHERE m1.k1 = 1 UNION SELECT m1.ent_id FROM mem1 m1 WHERE m1.k1 = 2)
        AND f.ent_id IN (SELECT m2.ent_id FROM mem2 m2 WHERE m2.k2 = 1)
    ),
    parsed AS (
      SELECT f.id, f.ent_id, f.period, r.key AS cat, (r.value #>> '{}')::float8 AS val
      FROM base_f f CROSS JOIN LATERAL jsonb_each(f.m) AS r(key, value)
    )
    SELECT p.period, agg.cat, round(agg.avg_v::numeric, 6) AS avg_v, agg.cnt
    FROM periods p
    LEFT JOIN (SELECT period, cat, avg(val) AS avg_v, count(DISTINCT id) AS cnt FROM parsed GROUP BY period, cat) agg
      ON agg.period = p.period
    ORDER BY p.period, agg.cat
  $q$ INTO j;
  UPDATE _m SET on_hit = COALESCE((j->0->'Planning'->>'Shared Hit Blocks')::int, 0);
END $$;

SELECT pg_stat_force_next_flush() \g /dev/null
UPDATE _m SET on_pgclass = COALESCE((SELECT heap_blks_hit::int FROM pg_statio_all_tables WHERE schemaname = 'pg_catalog' AND relname = 'pg_class'), 0);

SELECT on_pgclass <= 2 AS pgclass_hits_ok,
       on_hit <= off_hit * 2 + 40 AS plan_hits_ok
FROM _m;

-- 4) Verify cache invalidation when a 2-hop sift_scope index is created and dropped
CREATE TABLE links_a (id int PRIMARY KEY, sub_id int, ent_id int, grp_id int) WITH (autovacuum_enabled = false);
CREATE TABLE links_b (id int PRIMARY KEY, grp_id int, ent_id int) WITH (autovacuum_enabled = false);
CREATE INDEX links_a_ent_sub ON links_a (ent_id, sub_id) WHERE ent_id IS NOT NULL;
CREATE INDEX links_a_grp_sub ON links_a (grp_id, sub_id) WHERE grp_id IS NOT NULL;
CREATE INDEX links_b_ent_grp ON links_b (ent_id, grp_id);
CREATE INDEX links_b_grp_ent ON links_b (grp_id, ent_id);
INSERT INTO links_a VALUES (1, 1, 1, NULL), (2, 1, NULL, 10);
INSERT INTO links_b SELECT g, 10, g FROM generate_series(1, 500) g;
ANALYZE links_a, links_b;

-- Before creating the 2-hop scope index, no Union Semi-Probe is chosen.
DO $$
DECLARE
  plan_before text;
  plan_after text;
  plan_dropped text;
  q text := $q$
    SELECT e.id
    FROM ents e
    WHERE e.id <= 5
      AND e.id IN (
        SELECT ent_id FROM links_a WHERE sub_id = 1 AND ent_id IS NOT NULL
        UNION
        SELECT b.ent_id FROM links_a a JOIN links_b b ON b.grp_id = a.grp_id WHERE a.sub_id = 1
      )
  $q$;
  line text;
BEGIN
  plan_before := '';
  FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    plan_before := plan_before || line || E'\n';
  END LOOP;
  IF plan_before LIKE '%Sift Scope Union Semi-Probe%' THEN
    RAISE EXCEPTION 'unexpected union semi-probe before scope index creation: %', plan_before;
  END IF;

  EXECUTE $ddl$
    CREATE INDEX scope_twohop ON facts USING sift_scope (ent_id, d)
      WITH (base = col_idx,
            pairs = 'links_a(ent_id, sub_id) using links_a_ent_sub | links_a(grp_id, sub_id) using links_a_grp_sub via links_b(grp_id, ent_id) using links_b_ent_grp',
            refresh = 'manual')
  $ddl$;

  plan_after := '';
  FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    plan_after := plan_after || line || E'\n';
  END LOOP;
  IF plan_after NOT LIKE '%Sift Scope Union Semi-Probe%' THEN
    RAISE EXCEPTION 'union semi-probe not discovered after scope index creation: %', plan_after;
  END IF;

  EXECUTE 'DROP INDEX scope_twohop';

  plan_dropped := '';
  FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    plan_dropped := plan_dropped || line || E'\n';
  END LOOP;
  IF plan_dropped LIKE '%Sift Scope Union Semi-Probe%' THEN
    RAISE EXCEPTION 'stale union semi-probe still used after DROP INDEX: %', plan_dropped;
  END IF;
END $$;

DROP TABLE _res_on, _res_off, _m;
RESET search_path;
DROP SCHEMA union_semi_probe_plan_hits CASCADE;
