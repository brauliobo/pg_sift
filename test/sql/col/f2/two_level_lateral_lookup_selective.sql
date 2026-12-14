-- Selective single-entity 3-arm UNION ALL two-level aggregate with LEFT JOIN LATERAL
-- lookup table (50,000 rows) + bypass flag:
-- (a) clean derived sift_preagg hit (Pre-Aggregated Granules > 0, Stored Preaggregate Arms = 3),
-- (b) dirty/uncached bypass fallback (bounded buffers, zero temp spill, no full scan of dim_mappings),
-- (c) selective non-bypass rows (exact parity + bounded buffers, no full scan of dim_mappings).
-- requires: build col
\pset format unaligned
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TABLE sel_dim_entities (
  id int PRIMARY KEY,
  kind text NOT NULL
);

CREATE TABLE sel_dim_mappings (
  id int PRIMARY KEY,
  kind text NOT NULL,
  raw_cat text NOT NULL,
  raw_sub text NOT NULL,
  mapped_cat text,
  mapped_sub text,
  scope_ids int[]
);

CREATE TABLE sel_facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  payload jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO sel_dim_entities
SELECT i, CASE WHEN i % 2 = 0 THEN 'type_a' ELSE 'type_b' END
FROM generate_series(1, 200) i;

INSERT INTO sel_dim_mappings
SELECT i,
       CASE WHEN i % 2 = 0 THEN 'type_a' ELSE 'type_b' END,
       'raw_cat_' || (i / 10),
       'raw_sub_' || (i % 10),
       'mapped_cat_' || (i % 20),
       'mapped_sub_' || (i % 10),
       NULL::int[]
FROM generate_series(1, 50000) i;

CREATE UNIQUE INDEX sel_dim_mappings_uniq
  ON sel_dim_mappings (kind, raw_cat, raw_sub)
  WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL;
CREATE INDEX sel_dim_entities_col
  ON sel_dim_entities USING sift_col (id, kind) WITH (track_changes = id);
CREATE INDEX sel_dim_mappings_col
  ON sel_dim_mappings USING sift_col (id, kind, raw_cat, raw_sub, mapped_cat, mapped_sub, scope_ids) WITH (track_changes = id);

-- Selective entity_id = 1: 5 rows in 2025-07, all with payload ? 'mapped' = true (bypass).
INSERT INTO sel_facts
SELECT i, 1, date '2025-07-01' + i,
       jsonb_build_object(
         'mapped', true,
         'items', jsonb_build_array(
           jsonb_build_object('cat', 'mapped_cat_1', 'sub', 'mapped_sub_1', 'pol', 'positive', 'score', 9.0),
           jsonb_build_object('cat', 'mapped_cat_2', 'sub', 'mapped_sub_2', 'pol', 'negative', 'score', 5.0)
         )
       )
FROM generate_series(1, 5) i;

-- Other entities: 10,000 rows across entities 2..200.
INSERT INTO sel_facts
SELECT 100 + i, 2 + (i % 199), date '2025-01-01' + (i % 300),
       CASE WHEN i % 3 = 0 THEN jsonb_build_object('mapped', true) ELSE '{}'::jsonb END ||
       jsonb_build_object(
         'items', jsonb_build_array(
           jsonb_build_object('cat', 'raw_cat_1', 'sub', 'raw_sub_1', 'pol', 'positive', 'score', 8.0),
           jsonb_build_object('cat', 'raw_cat_2', 'sub', 'raw_sub_2', 'pol', 'neutral', 'score', 6.0)
         )
       )
FROM generate_series(1, 10000) i;

VACUUM (FREEZE, ANALYZE) sel_dim_entities, sel_dim_mappings, sel_facts;

CREATE INDEX sel_facts_col ON sel_facts USING sift_col (id, entity_id, event_date, payload)
WITH (
  key_order = 'entity_id, event_date',
  preagg = 'off',
  paths = 'payload.mapped astext, payload.items[]{cat astext, sub astext, pol astext, score float8}'
);

CREATE INDEX sel_facts_preagg ON sel_facts USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
WITH (
  unnest = 'payload.items',
  granularity = 'granule',
  dims = 'mapped_cat, mapped_sub',
  measures = 'avg(score), count(score), buckets(score, 6, 8), per_fact',
  element_enum = 'pol',
  list_lookup = 'entity_id -> sel_dim_entities(id, kind) | sel_dim_mappings(kind, raw_cat=cat, raw_sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[] AND mapped_cat IS NOT NULL bypass payload.mapped'
);

ANALYZE sel_dim_entities, sel_dim_mappings, sel_facts;

CREATE FUNCTION pg_temp.sel_query() RETURNS text LANGUAGE sql AS $$
SELECT $q$
WITH mapped_rows AS MATERIALIZED (
  SELECT f.id, f.entity_id, mo.cat, mo.sub, mo.pol, mo.score
  FROM sel_facts f
  JOIN sel_dim_entities e ON e.id = f.entity_id
  JOIN LATERAL (
    SELECT
      CASE WHEN jsonb_exists(f.payload, 'mapped') THEN it.cat ELSE m.mapped_cat END AS cat,
      CASE WHEN jsonb_exists(f.payload, 'mapped') THEN it.sub ELSE m.mapped_sub END AS sub,
      it.pol, it.score
    FROM LATERAL (
      SELECT x.cat, x.sub, x.pol, x.score
      FROM jsonb_to_recordset(f.payload->'items') AS x(cat text, sub text, pol text, score float8)
      WHERE x.score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT dm.mapped_cat, dm.mapped_sub
      FROM sel_dim_mappings dm
      WHERE COALESCE(dm.scope_ids, '{}'::int[]) = '{}'::int[]
        AND dm.mapped_cat IS NOT NULL
        AND dm.kind = e.kind
        AND dm.raw_cat = it.cat
        AND dm.raw_sub = it.sub
        AND NOT jsonb_exists(f.payload, 'mapped')
      LIMIT 1
    ) m ON true
  ) mo ON true
  WHERE f.entity_id = 1
    AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-07-31'
),
rolled AS (
  SELECT id, entity_id, cat, sub, avg(score) AS score,
         count(*) FILTER (WHERE pol = 'positive') AS pos_cnt
  FROM mapped_rows WHERE cat IS NOT NULL GROUP BY id, entity_id, cat, sub
  UNION ALL
  SELECT id, entity_id, cat, NULL::text, avg(score),
         count(*) FILTER (WHERE pol = 'positive')
  FROM mapped_rows WHERE cat IS NOT NULL GROUP BY id, entity_id, cat
  UNION ALL
  SELECT id, entity_id, NULL::text, NULL::text, avg(score),
         count(*) FILTER (WHERE pol = 'positive')
  FROM mapped_rows GROUP BY id, entity_id
)
SELECT COALESCE(cat, 'overall') AS cat, sub,
       round(avg(score)::numeric, 4) AS avg_score,
       sum(pos_cnt) AS pos,
       count(DISTINCT id) AS facts_cnt
FROM rolled
GROUP BY cat, sub
ORDER BY 1, 2 NULLS FIRST
$q$
$$;

CREATE FUNCTION pg_temp.check_case(
  label text,
  expect_preagg bool,
  force_sift bool DEFAULT false,
  disable_nestloop bool DEFAULT false,
  OUT case_name text,
  OUT parity bool,
  OUT preagg_ok bool,
  OUT buffers_ok bool,
  OUT no_temp_spill bool
) LANGUAGE plpgsql AS $$
DECLARE
  q text := pg_temp.sel_query();
  plan jsonb;
  two jsonb;
  root_node jsonb;
  bufs bigint;
  temps bigint;
  actual text[];
  expected text[];
BEGIN
  case_name := label;
  PERFORM set_config('sift.enable_agg', 'on', true);
  PERFORM set_config('sift.agg_force', CASE WHEN force_sift THEN 'on' ELSE 'off' END, true);
  PERFORM set_config('enable_nestloop', CASE WHEN disable_nestloop THEN 'off' ELSE 'on' END, true);
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan;
  root_node := plan->0->'Plan';
  bufs := COALESCE((root_node->>'Shared Hit Blocks')::bigint, 0)
        + COALESCE((root_node->>'Shared Read Blocks')::bigint, 0);
  temps := COALESCE((root_node->>'Temp Read Blocks')::bigint, 0)
         + COALESCE((root_node->>'Temp Written Blocks')::bigint, 0);
  two := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
  IF expect_preagg THEN
    preagg_ok := two IS NOT NULL
      AND COALESCE((two->>'Pre-Aggregated Granules')::int, 0) > 0
      AND COALESCE((two->>'Stored Preaggregate Arms')::int, 0) = 3;
  ELSE
    preagg_ok := true;
  END IF;
  buffers_ok := CASE WHEN current_setting('debug_assertions') = 'on' THEN true ELSE bufs < 500 END;
  no_temp_spill := temps = 0;
  EXECUTE 'SELECT array_agg(t::text ORDER BY t::text) FROM (' || q || ') t' INTO actual;
  PERFORM set_config('sift.enable_agg', 'off', true);
  PERFORM set_config('enable_nestloop', 'on', true);
  EXECUTE 'SELECT array_agg(t::text ORDER BY t::text) FROM (' || q || ') t' INTO expected;
  parity := actual IS NOT DISTINCT FROM expected;
END $$;

-- (a) Clean derived sift_preagg hit on selective single-entity bypass query.
SELECT * FROM pg_temp.check_case('clean_preagg', true, false, false);

-- (b) Dirty/uncached fallback (drop preagg; all 5 rows still have bypass set):
-- test both default planner and forced sift + enable_nestloop=off (non-probed lookup plan).
DROP INDEX sel_facts_preagg;
SELECT * FROM pg_temp.check_case('uncached_bypass_default', false, false, false);
SELECT * FROM pg_temp.check_case('uncached_bypass_forced_non_probed', false, true, true);

-- (c) Selective non-bypass rows (2 rows without payload ? 'mapped'):
-- exact parity + bounded buffers, never full-scanning 50,000 dim_mappings rows.
INSERT INTO sel_facts VALUES
  (90001, 1, '2025-07-10', '{"items": [{"cat": "raw_cat_1", "sub": "raw_sub_1", "pol": "positive", "score": 7.0}]}'),
  (90002, 1, '2025-07-11', '{"items": [{"cat": "raw_cat_2", "sub": "raw_sub_2", "pol": "negative", "score": 4.0}]}');

SELECT * FROM pg_temp.check_case('selective_non_bypass_default', false, false, false);
SELECT * FROM pg_temp.check_case('selective_non_bypass_forced_non_probed', false, true, true);

-- (d) Planner costing without usable B-tree index on dim_mappings:
-- eager hash build of 50,000 rows must be priced realistically (never a tiny ~900 cost).
DROP INDEX sel_dim_mappings_uniq;
CREATE FUNCTION pg_temp.check_unindexed_cost(
  OUT cost_priced_ok bool
) LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  two jsonb;
BEGIN
  PERFORM set_config('sift.enable_agg', 'on', true);
  PERFORM set_config('sift.agg_force', 'off', true);
  PERFORM set_config('enable_nestloop', 'off', true);
  EXECUTE 'EXPLAIN (FORMAT JSON) ' || pg_temp.sel_query() INTO plan;
  two := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
  cost_priced_ok := two IS NULL OR (two->>'Total Cost')::numeric >= 1500;
END $$;
SELECT * FROM pg_temp.check_unindexed_cost();

DROP TABLE sel_facts, sel_dim_mappings, sel_dim_entities;

-- (e) DISTINCT ON LEFT JOIN streamed-arms (Streamed Arms >= 2) at 4,096 vs 16,384 lookup rows:
-- asserts O(1) lazy probing + cross-arm sharing (delta_blks(16k) / delta_blks(4k) <= 1.25),
-- duplicate-key DISTINCT ON tie-breaking, unmatched/NULL rows, and bidirectional EXCEPT ALL parity.
CREATE TABLE don_dim_entities (
  id int PRIMARY KEY,
  kind text NOT NULL
);
CREATE TABLE don_dim_mappings (
  id int PRIMARY KEY,
  kind text NOT NULL,
  raw_cat text NOT NULL,
  raw_sub text NOT NULL,
  mapped_cat text,
  mapped_sub text,
  priority int NOT NULL
);
CREATE TABLE don_facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  payload jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO don_dim_entities
SELECT i, CASE WHEN i % 2 = 0 THEN 'type_a' ELSE 'type_b' END
FROM generate_series(1, 50) i;

-- Seed 4,096 lookup rows with intentional duplicate (kind, raw_cat, raw_sub) keys
-- having different priorities so DISTINCT ON tie-breaking is exercised.
INSERT INTO don_dim_mappings
SELECT i,
       CASE WHEN i % 2 = 0 THEN 'type_a' ELSE 'type_b' END,
       'cat_' || ((i - 1) / 4),
       'sub_' || ((i - 1) % 2),
       'mcat_' || ((i - 1) % 31) || '_p' || (i % 7),
       'msub_' || ((i - 1) % 13),
       (i % 7)
FROM generate_series(1, 4096) i;

CREATE INDEX don_dim_mappings_lookup_idx
  ON don_dim_mappings (kind, raw_cat, raw_sub, priority DESC, id ASC);

-- 8 selective facts for entity_id IN (1, 2) including matched duplicate keys and unmatched keys (NULL lookup).
INSERT INTO don_facts
SELECT i, 1 + (i % 2), date '2025-07-01' + i,
       jsonb_build_object(
         'items', jsonb_build_array(
           jsonb_build_object('cat', 'cat_' || (i % 4), 'sub', 'sub_' || (i % 2), 'pol', 'positive', 'score', 8.0 + (i % 3)),
           jsonb_build_object('cat', 'cat_unmatched_' || i, 'sub', 'sub_none', 'pol', 'negative', 'score', 3.0)
         )
       )
FROM generate_series(1, 8) i;

INSERT INTO don_facts
SELECT 100 + i, 3 + (i % 48), date '2025-01-01' + (i % 300),
       jsonb_build_object(
         'items', jsonb_build_array(
           jsonb_build_object('cat', 'cat_1', 'sub', 'sub_0', 'pol', 'positive', 'score', 7.0)
         )
       )
FROM generate_series(1, 2000) i;

VACUUM (FREEZE, ANALYZE) don_dim_entities, don_dim_mappings, don_facts;
CREATE INDEX don_facts_col ON don_facts USING sift_col (id, entity_id, event_date, payload)
WITH (
  key_order = 'entity_id, event_date',
  preagg = 'off',
  paths = 'payload.items[]{cat astext, sub astext, pol astext, score float8}'
);
ANALYZE don_dim_entities, don_dim_mappings, don_facts;

CREATE FUNCTION pg_temp.don_query() RETURNS text LANGUAGE sql AS $$
SELECT $q$
WITH mapped AS (
  SELECT f.id, f.entity_id,
         m.mapped_cat AS cat,
         m.mapped_sub AS sub,
         it.pol, it.score
  FROM don_facts f
  JOIN don_dim_entities e ON e.id = f.entity_id
  JOIN LATERAL (
    SELECT x.cat, x.sub, x.pol, x.score
    FROM jsonb_to_recordset(f.payload->'items') AS x(cat text, sub text, pol text, score float8)
    WHERE x.score IS NOT NULL
  ) it ON true
  LEFT JOIN (
    SELECT DISTINCT ON (kind, raw_cat, raw_sub)
           kind, raw_cat, raw_sub, mapped_cat, mapped_sub
    FROM don_dim_mappings
    ORDER BY kind, raw_cat, raw_sub, priority DESC, id ASC
  ) m ON m.kind = e.kind AND m.raw_cat = it.cat AND m.raw_sub = it.sub
  WHERE f.entity_id IN (1, 2)
    AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-07-31'
),
rolled AS (
  SELECT id, 'detail'::text AS lvl, cat, sub, avg(score) AS score,
         count(id) FILTER (WHERE pol = 'positive') AS pos_cnt
  FROM mapped GROUP BY id, cat, sub
  UNION ALL
  SELECT id, 'cat'::text AS lvl, cat, NULL::text, avg(score),
         count(id) FILTER (WHERE pol = 'positive')
  FROM mapped GROUP BY id, cat
  UNION ALL
  SELECT id, 'overall'::text AS lvl, NULL::text, NULL::text, avg(score),
         count(id) FILTER (WHERE pol = 'positive')
  FROM mapped GROUP BY id
)
SELECT lvl, COALESCE(cat, 'unmapped') AS cat, sub,
       round(avg(score)::numeric, 4) AS avg_score,
       sum(pos_cnt) AS pos,
       count(DISTINCT id) AS facts_cnt
FROM rolled
GROUP BY lvl, cat, sub
ORDER BY 1, 2, 3 NULLS FIRST
$q$
$$;

CREATE FUNCTION pg_temp.run_don_check(
  OUT streamed_arms int,
  OUT bufs bigint,
  OUT temps bigint,
  OUT parity bool
) LANGUAGE plpgsql AS $$
DECLARE
  q text := pg_temp.don_query();
  plan jsonb;
  two jsonb;
  root_node jsonb;
  diff_ab int;
  diff_ba int;
BEGIN
  PERFORM set_config('sift.enable_agg', 'on', true);
  PERFORM set_config('sift.agg_force', 'on', true);
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan;
  root_node := plan->0->'Plan';
  bufs := COALESCE((root_node->>'Shared Hit Blocks')::bigint, 0)
        + COALESCE((root_node->>'Shared Read Blocks')::bigint, 0);
  temps := COALESCE((root_node->>'Temp Read Blocks')::bigint, 0)
         + COALESCE((root_node->>'Temp Written Blocks')::bigint, 0);
  two := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
  streamed_arms := COALESCE((two->>'Streamed Arms')::int, 0);

  CREATE TEMP TABLE IF NOT EXISTS _don_sift (lvl text, cat text, sub text, avg_score numeric, pos bigint, facts_cnt bigint);
  CREATE TEMP TABLE IF NOT EXISTS _don_pg (lvl text, cat text, sub text, avg_score numeric, pos bigint, facts_cnt bigint);
  TRUNCATE _don_sift, _don_pg;
  EXECUTE 'INSERT INTO _don_sift ' || q;
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE 'INSERT INTO _don_pg ' || q;
  SELECT count(*) INTO diff_ab FROM (SELECT * FROM _don_sift EXCEPT ALL SELECT * FROM _don_pg) d;
  SELECT count(*) INTO diff_ba FROM (SELECT * FROM _don_pg EXCEPT ALL SELECT * FROM _don_sift) d;
  parity := (diff_ab = 0 AND diff_ba = 0);
END $$;

CREATE TEMP TABLE don_metrics (sz int, streamed_arms int, bufs bigint, temps bigint, parity bool);
INSERT INTO don_metrics SELECT 4096, * FROM pg_temp.run_don_check();

-- Grow lookup table 4x to 16,384 rows (same matching keys, 12,288 extra non-matching rows).
INSERT INTO don_dim_mappings
SELECT i,
       CASE WHEN i % 2 = 0 THEN 'type_a' ELSE 'type_b' END,
       'cat_' || ((i - 1) / 4),
       'sub_' || ((i - 1) % 2),
       'mcat_' || ((i - 1) % 31) || '_p' || (i % 7),
       'msub_' || ((i - 1) % 13),
       (i % 7)
FROM generate_series(4097, 16384) i;
VACUUM (FREEZE, ANALYZE) don_dim_mappings;

INSERT INTO don_metrics SELECT 16384, * FROM pg_temp.run_don_check();

SELECT
  (SELECT parity FROM don_metrics WHERE sz = 4096)
    AND (SELECT parity FROM don_metrics WHERE sz = 16384) AS parity_ok,
  (SELECT streamed_arms >= 2 FROM don_metrics WHERE sz = 4096)
    AND (SELECT streamed_arms >= 2 FROM don_metrics WHERE sz = 16384) AS streamed_ok,
  (SELECT temps = 0 FROM don_metrics WHERE sz = 4096)
    AND (SELECT temps = 0 FROM don_metrics WHERE sz = 16384) AS no_spill_ok,
  (SELECT bufs < CASE WHEN current_setting('debug_assertions') = 'on' THEN 2500 ELSE 500 END FROM don_metrics WHERE sz = 16384)
    AND ((SELECT bufs FROM don_metrics WHERE sz = 16384)::numeric
         <= GREATEST((SELECT bufs FROM don_metrics WHERE sz = 4096), 1)::numeric * 1.25) AS scale_ok;

DROP TABLE don_facts, don_dim_mappings, don_dim_entities;
DROP EXTENSION pg_sift;
