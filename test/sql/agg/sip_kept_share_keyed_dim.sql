-- Analytics Track 11 / Worker 11A: SIP kept_share() osel floor + keyed_dim() filter-dim propagation
-- F2-focused, <1s wall time, 100% domain-neutral.
BEGIN;
SET LOCAL client_min_messages = warning;
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL work_mem = '64kB';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

-- 1. Domain-neutral temp fixture
CREATE TEMP TABLE sources_dim (
  id int PRIMARY KEY,
  slug text NOT NULL UNIQUE,
  enabled boolean NOT NULL DEFAULT false
);
INSERT INTO sources_dim
SELECT g, CASE WHEN g = 1 THEN 'alpha' ELSE 'src_' || g END, (g <= 5)
FROM generate_series(1, 1000) g;
ANALYZE sources_dim;

CREATE TEMP TABLE entities (
  id int PRIMARY KEY,
  name text NOT NULL
);
INSERT INTO entities SELECT g, 'ent_' || g FROM generate_series(1, 40) g;
ANALYZE entities;

CREATE TEMP TABLE entity_clusters (
  cluster_id int NOT NULL,
  entity_id int NOT NULL,
  PRIMARY KEY (entity_id, cluster_id)
);
INSERT INTO entity_clusters
SELECT 1 + ((g - 1) / 10), g FROM generate_series(1, 40) g;
ANALYZE entity_clusters;

CREATE TEMP TABLE label_maps (
  entity_id int NOT NULL,
  raw_cat text NOT NULL,
  raw_sub text NOT NULL,
  norm_cat text NOT NULL,
  norm_sub text NOT NULL,
  pad text NOT NULL,
  PRIMARY KEY (entity_id, raw_cat, raw_sub)
);
INSERT INTO label_maps
SELECT e, 'cat_' || c, 'sub_' || s, 'nc_' || (c % 4), 'ns_' || (s % 4), repeat('p', 350)
FROM generate_series(1, 40) e,
     generate_series(1, 5) c,
     generate_series(1, 5) s;
ANALYZE label_maps;

CREATE TEMP TABLE facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  source_id int NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamptz,
  score int NOT NULL,
  doc jsonb NOT NULL,
  pad text NOT NULL
);
ALTER TABLE facts ALTER COLUMN pad SET STORAGE PLAIN;

WITH templates AS (
  SELECT t,
         (CASE WHEN t % 10 = 0 THEN '{"mapped":"yes"}'::jsonb ELSE '{}'::jsonb END
          || jsonb_build_object(
               'items', jsonb_build_array(
                 jsonb_build_object('cat', 'cat_' || (1 + (t % 5)), 'sub', 'sub_' || (1 + (t % 5)), 'val', 1),
                 jsonb_build_object('cat', 'cat_' || (1 + ((t+1) % 5)), 'sub', 'sub_' || (1 + ((t+2) % 5)), 'val', 2),
                 jsonb_build_object('cat', 'cat_' || (1 + ((t+2) % 5)), 'sub', 'sub_' || (1 + ((t+4) % 5)), 'val', 3),
                 jsonb_build_object('cat', 'cat_' || (1 + ((t+3) % 5)), 'sub', 'sub_' || (1 + ((t+1) % 5)), 'val', 4)
               )
             )) AS doc,
         repeat('x', 1500) AS pad
  FROM generate_series(0, 24) t
)
INSERT INTO facts
SELECT
  g,
  1 + ((g - 1) % 40),
  CASE WHEN g % 100 < 72 THEN 1 ELSE 2 + (g % 10) END,
  DATE '2025-01-01' + ((g - 1) % 365),
  NULL,
  1 + (g % 5),
  tp.doc,
  tp.pad
FROM generate_series(1, 2100) g
JOIN templates tp ON tp.t = g % 25;

CREATE INDEX facts_sift_idx ON facts USING sift_col (
  id, entity_id, source_id, event_date, deleted_at, score, doc
) WITH (
  paths = 'doc.items[]{cat astext, sub astext, val int4}, doc.mapped astext',
  scope = 'cluster: entity_id -> entity_clusters(entity_id, cluster_id)'
);
ANALYZE facts;

-- Uniform table for positive SIP control (osel floor keeps SIP active when unskewed)
CREATE TEMP TABLE facts_unif (
  id int PRIMARY KEY,
  source_id int NOT NULL,
  score int NOT NULL
);
INSERT INTO facts_unif
SELECT g, 1 + ((g - 1) % 1000), 1 + (g % 5)
FROM generate_series(1, 2100) g;
CREATE INDEX facts_unif_sift_idx ON facts_unif USING sift_col (id, source_id, score);
ANALYZE facts_unif;

CREATE FUNCTION pg_temp.plan_stats(q text)
RETURNS TABLE(sift_aggs int, sip_scans int, cte_scans int, scope_routes int, idx_scans int)
LANGUAGE plpgsql AS $$
DECLARE
  line text;
  sa int := 0; sj int := 0; cs int := 0; sr int := 0; ix int := 0;
BEGIN
  FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    IF line LIKE '%Custom Scan (Sift Aggregate)%' THEN sa := sa + 1; END IF;
    IF line LIKE '%Custom Scan (Sift Join Filter)%' THEN sj := sj + 1; END IF;
    IF line LIKE '%CTE Scan on%' THEN cs := cs + 1; END IF;
    IF line LIKE '%Scope Route:%' THEN sr := sr + 1; END IF;
    IF line LIKE '%Index Scan using facts_pkey%' THEN ix := ix + 1; END IF;
  END LOOP;
  RETURN QUERY SELECT sa, sj, cs, sr, ix;
END;
$$;

CREATE FUNCTION pg_temp.assert_parity(label text, q text) RETURNS bool
LANGUAGE plpgsql AS $$
DECLARE
  pg_res jsonb;
  sift_res jsonb;
BEGIN
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE 'SELECT coalesce(jsonb_agg(t ORDER BY t::text), ''[]''::jsonb) FROM (' || q || ') t' INTO pg_res;
  PERFORM set_config('sift.enable_agg', 'on', true);
  EXECUTE 'SELECT coalesce(jsonb_agg(t ORDER BY t::text), ''[]''::jsonb) FROM (' || q || ') t' INTO sift_res;
  IF pg_res IS DISTINCT FROM sift_res THEN
    RAISE EXCEPTION 'PARITY MISMATCH [%]: pg=% sift=%', label, left(pg_res::text, 300), left(sift_res::text, 300);
  END IF;
  RETURN true;
END;
$$;

-- 2. Task 1 target gate: 3-arm CTE + skewed lookup-dim filter + keyed lateral label_maps
SELECT 't1_target' AS tc,
       sift_aggs >= 3 AS all_arms_sift,
       sip_scans = 0 AS no_sip,
       cte_scans = 0 AS no_cte,
       scope_routes >= 3 AS all_arms_scoped,
       pg_temp.assert_parity('t1_3arm_cte', q) AS parity
FROM (
  SELECT $Q$
    WITH periods(pid, dr) AS (
      VALUES (1, daterange(DATE '2025-01-01', DATE '2025-04-01', '[)')),
             (2, daterange(DATE '2025-04-01', DATE '2025-07-01', '[)'))
    ),
    base_facts AS (
      SELECT f.id, f.entity_id, f.score, f.doc, p.pid
      FROM facts f
      JOIN sources_dim s ON s.id = f.source_id
      JOIN entities e ON e.id = f.entity_id
      JOIN entity_clusters ec ON ec.entity_id = e.id AND ec.cluster_id = 1
      JOIN periods p ON f.event_date <@ p.dr
      WHERE f.deleted_at IS NULL
        AND s.slug = 'alpha'
        AND s.enabled IS TRUE
    ),
    mapped_items AS (
      SELECT bf.pid,
             COALESCE(m.norm_cat, elem.cat) AS cat,
             COALESCE(m.norm_sub, elem.sub) AS sub,
             elem.val
      FROM base_facts bf
      CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->'items') AS elem(cat text, sub text, val int)
      LEFT JOIN LATERAL (
        SELECT lm.norm_cat, lm.norm_sub
        FROM label_maps lm
        WHERE lm.entity_id = bf.entity_id
          AND lm.raw_cat = elem.cat
          AND lm.raw_sub = elem.sub
          AND NOT (bf.doc ? 'mapped')
        LIMIT 1
      ) m ON true
    )
    SELECT 1 AS arm, pid, cat AS k, count(*)::bigint AS c, sum(val)::bigint AS v
    FROM mapped_items GROUP BY pid, cat
    UNION ALL
    SELECT 2 AS arm, pid, sub AS k, count(*)::bigint AS c, sum(val)::bigint AS v
    FROM mapped_items GROUP BY pid, sub
    UNION ALL
    SELECT 3 AS arm, pid, 'all' AS k, count(*)::bigint AS c, sum(score)::bigint AS v
    FROM base_facts GROUP BY pid
  $Q$ AS q
) t, LATERAL pg_temp.plan_stats(q);

-- 3. Negative control: 1-row PK lookup must stay on PG Index Scan
SELECT 't1_neg_pk_lookup' AS tc,
       idx_scans = 1 AS pk_idx_scan,
       sift_aggs = 0 AS no_sift,
       pg_temp.assert_parity('t1_neg_pk_lookup', q) AS parity
FROM (
  SELECT $Q$
    SELECT id, count(*)::bigint AS c, sum(score)::bigint AS s
    FROM facts WHERE id = 42 GROUP BY id
  $Q$ AS q
) t, LATERAL pg_temp.plan_stats(q);

-- 4. Fix #1 SIP controls (disable PG scans to expose Sift Join Filter selection directly)
DO $$
DECLARE
  q_skew text := $Q$
    SELECT f.id, f.score
    FROM facts f
    JOIN sources_dim s ON s.id = f.source_id
    WHERE f.deleted_at IS NULL AND s.slug = 'alpha' AND s.enabled IS TRUE
  $Q$;
  q_unif text := $Q$
    SELECT f.id, f.score
    FROM facts_unif f
    JOIN sources_dim s ON s.id = f.source_id
    WHERE s.slug = 'alpha' AND s.enabled IS TRUE
  $Q$;
  st_skew record;
  st_unif record;
BEGIN
  PERFORM set_config('enable_seqscan', 'off', true);
  PERFORM set_config('enable_indexscan', 'off', true);
  PERFORM set_config('enable_indexonlyscan', 'off', true);
  PERFORM set_config('enable_bitmapscan', 'off', true);
  SELECT * INTO st_skew FROM pg_temp.plan_stats(q_skew);
  SELECT * INTO st_unif FROM pg_temp.plan_stats(q_unif);
  IF st_skew.sip_scans <> 0 THEN
    RAISE EXCEPTION 'SIP SKEW GUARD FAILED: expected 0 sip_scans on 72%% MCV key, got %', st_skew.sip_scans;
  END IF;
  IF st_unif.sip_scans <> 1 THEN
    RAISE EXCEPTION 'SIP UNIFORM CONTROL FAILED: expected 1 sip_scan on unskewed dim, got %', st_unif.sip_scans;
  END IF;
  PERFORM set_config('enable_seqscan', 'on', true);
  PERFORM set_config('enable_indexscan', 'on', true);
  PERFORM set_config('enable_indexonlyscan', 'on', true);
  PERFORM set_config('enable_bitmapscan', 'on', true);
  PERFORM pg_temp.assert_parity('t1_sip_skew', q_skew);
  PERFORM pg_temp.assert_parity('t1_sip_unif', q_unif);
END $$;

-- 5. Fix #2 safety guards: JOIN_ANTI, JOIN_LEFT, and volatile qual on earlier dim
SELECT 't1_anti_join_guard' AS tc,
       sift_aggs >= 1 AS pushed,
       pg_temp.assert_parity('t1_anti_join_guard', q) AS parity
FROM (
  SELECT $Q$
    SELECT COALESCE(m.norm_cat, 'none') AS cat, count(*)::bigint AS c
    FROM facts f
    LEFT JOIN LATERAL (
      SELECT lm.norm_cat FROM label_maps lm
      WHERE lm.entity_id = f.entity_id AND lm.raw_cat = 'cat_1' AND lm.raw_sub = 'sub_1'
      LIMIT 1
    ) m ON true
    WHERE f.deleted_at IS NULL
      AND NOT EXISTS (
        SELECT 1 FROM entity_clusters ec
        WHERE ec.entity_id = f.entity_id AND ec.cluster_id = 1
      )
    GROUP BY 1
  $Q$ AS q
) t, LATERAL pg_temp.plan_stats(q);

SELECT 't1_left_join_guard' AS tc,
       sift_aggs >= 1 AS pushed,
       pg_temp.assert_parity('t1_left_join_guard', q) AS parity
FROM (
  SELECT $Q$
    SELECT COALESCE(m.norm_cat, 'none') AS cat, count(s.slug)::bigint AS cs, count(*)::bigint AS c
    FROM facts f
    LEFT JOIN sources_dim s ON s.id = f.source_id AND s.slug = 'alpha'
    LEFT JOIN LATERAL (
      SELECT lm.norm_cat FROM label_maps lm
      WHERE lm.entity_id = f.entity_id AND lm.raw_cat = 'cat_1' AND lm.raw_sub = 'sub_1'
      LIMIT 1
    ) m ON true
    WHERE f.deleted_at IS NULL
    GROUP BY 1
  $Q$ AS q
) t, LATERAL pg_temp.plan_stats(q);

CREATE TEMP SEQUENCE vol_seq;
CREATE FUNCTION pg_temp.vol_bump(int) RETURNS boolean
LANGUAGE plpgsql VOLATILE AS $$ BEGIN RETURN nextval('vol_seq') >= 0; END $$;

SELECT 't1_volatile_dim_guard' AS tc,
       pg_temp.assert_parity('t1_volatile_dim_guard', q) AS parity
FROM (
  SELECT $Q$
    SELECT COALESCE(m.norm_cat, elem.cat) AS cat, count(*)::bigint AS c
    FROM facts f
    JOIN sources_dim s ON s.id = f.source_id AND pg_temp.vol_bump(s.id)
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS elem(cat text, sub text, val int)
    LEFT JOIN LATERAL (
      SELECT lm.norm_cat FROM label_maps lm
      WHERE lm.entity_id = f.entity_id AND lm.raw_cat = elem.cat AND lm.raw_sub = elem.sub AND NOT (f.doc ? 'mapped')
      LIMIT 1
    ) m ON true
    WHERE f.deleted_at IS NULL
    GROUP BY 1
  $Q$ AS q
) t;

ROLLBACK;
