-- Regression test:
-- 1. A bound list_lookup preagg (derived_list_preagg) must only charge the
--    deferred lookup dimension for the uncovered share of granules/rows, not
--    the full scan+load cost when the preagg answers the table.
-- 2. plan_cte_scan_est_rows() must handle JOIN_SEMI Merge/Hash/NestLoop CTEs
--    over an IndexOnlyScan/IndexScan/BitmapHeapScan so the plain-PG comparison
--    cost is not collapsed by cross-table semi-join underestimation.
\set ON_ERROR_STOP on
\set QUIET on
SELECT current_setting('server_version_num')::int >= 180000 AS has_sift_explain \gset
\if :has_sift_explain
\set QUIET off
CREATE EXTENSION IF NOT EXISTS pg_sift;

SET work_mem = '256MB';
SET jit = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE ents (
  id int PRIMARY KEY,
  kind text NOT NULL,
  region text NOT NULL
);
CREATE INDEX ents_filter_idx ON ents (kind, region);

CREATE TABLE mem1 (
  id serial PRIMARY KEY,
  grp_id int NOT NULL,
  entity_id int NOT NULL,
  deleted_at timestamp
);
CREATE UNIQUE INDEX mem1_active_pairs ON mem1 (grp_id, entity_id) WHERE deleted_at IS NULL;

CREATE TABLE maps (
  id int PRIMARY KEY,
  scopes int[],
  kind text NOT NULL,
  k1 text NOT NULL,
  k2 text NOT NULL,
  out_k1 text,
  out_k2 text
);
CREATE UNIQUE INDEX maps_uniq ON maps (COALESCE(scopes, '{}'::int[]), kind, k1, k2);
CREATE INDEX maps_journal ON maps USING sift_col (id) WITH (track_changes = id);
CREATE INDEX ents_col ON ents USING sift_col (id, kind, region) WITH (track_changes = id);

CREATE TABLE facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  ts date NOT NULL,
  deleted_at timestamp,
  doc jsonb NOT NULL
);
CREATE INDEX facts_entity_idx ON facts (entity_id);

INSERT INTO ents
SELECT g, 'k' || (g % 2), CASE WHEN g <= 100 THEN 'R1' ELSE 'R' || (2 + (g % 4)) END
FROM generate_series(1, 500) g;

INSERT INTO mem1 (grp_id, entity_id, deleted_at)
SELECT 1, g, NULL::timestamp FROM generate_series(1, 60) g
UNION ALL
SELECT 1, 10000 + g, NULL::timestamp FROM generate_series(1, 940) g
UNION ALL
SELECT 2 + (g % 49), 20000 + g, NULL::timestamp FROM generate_series(1, 15000) g
ON CONFLICT DO NOTHING;

INSERT INTO maps
SELECT g, '{}'::int[], 'k' || (g % 2), 'c' || ((g / 2) % 5), 's' || ((g / 10) % 10),
       'M' || ((g / 2) % 3), 'S' || ((g / 10) % 6)
FROM generate_series(0, 99) g
ON CONFLICT DO NOTHING;
INSERT INTO maps
SELECT 1000 + g, '{}'::int[], 'k' || (g % 2), 'pad_c' || (g % 200), 'pad_s' || g, 'MX', 'SX'
FROM generate_series(1, 50000) g
ON CONFLICT DO NOTHING;

INSERT INTO facts
SELECT g,
       1 + (g % 500),
       date '2025-09-01' + ((g * 365 / 20000)::int % 365),
       NULL,
       jsonb_build_object(
         'items', jsonb_build_array(
           jsonb_build_object('k1', 'c' || (g % 5), 'k2', 's' || (g % 10), 'tag', 'p', 'val', 6.0 + (g % 4)),
           jsonb_build_object('k1', 'c' || ((g + 1) % 5), 'k2', 's' || ((g + 1) % 10), 'tag', 'q', 'val', 8.0)
         )
       )
FROM generate_series(1, 20000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
  WITH (key_order = 'entity_id, ts',
        paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
        preagg = basic);
CREATE INDEX facts_month ON facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
  WITH (base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2',
        measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact', element_enum = tag,
        list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scopes, ''{}''::int[]) = ''{}''::int[] AND out_k1 IS NOT NULL bypass doc.fixed',
        granularity = part) WHERE deleted_at IS NULL;

VACUUM ANALYZE ents, mem1, maps, facts;

DO $$
DECLARE
  p_def jsonb;
  p_single jsonb;
  def_txt text;
  single_cost numeric;
  maps_seq_cost numeric;
  q_multi_arm text := $q$
    WITH ent_set AS MATERIALIZED (
      SELECT id, kind FROM ents
      WHERE id IN (SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND grp_id IN (1))
        AND region IN ('R1')
    ),
    periods(p) AS (VALUES ('cur'), ('prev')),
    sliced AS NOT MATERIALIZED (
      SELECT f.id, f.entity_id, f.doc, e.kind, 'cur'::text AS bp
      FROM facts f JOIN ent_set e ON e.id = f.entity_id
      WHERE f.deleted_at IS NULL AND f.ts >= '2026-08-01' AND f.ts <= '2026-08-31'
      UNION ALL
      SELECT f.id, f.entity_id, f.doc, e.kind, 'prev'::text AS bp
      FROM facts f JOIN ent_set e ON e.id = f.entity_id
      WHERE f.deleted_at IS NULL AND f.ts >= '2026-07-01' AND f.ts <= '2026-07-31'
    ),
    base AS NOT MATERIALIZED (
      SELECT s.id, s.entity_id, s.bp,
        CASE WHEN jsonb_exists(s.doc, 'fixed') THEN x.k1 ELSE m.out_k1 END AS out1,
        CASE WHEN jsonb_exists(s.doc, 'fixed') THEN x.k2 ELSE m.out_k2 END AS out2,
        x.tag, x.val
      FROM sliced s
      JOIN LATERAL jsonb_to_recordset(s.doc['items']) AS x(k1 text, k2 text, tag text, val float8) ON x.val IS NOT NULL
      LEFT JOIN LATERAL (
        SELECT out_k1, out_k2 FROM maps mp
        WHERE COALESCE(mp.scopes, '{}'::int[]) = '{}'::int[]
          AND mp.kind = s.kind AND mp.k1 = x.k1 AND mp.k2 = x.k2
          AND mp.out_k1 IS NOT NULL AND NOT jsonb_exists(s.doc, 'fixed')
        LIMIT 1
      ) m ON true
    ),
    arms AS (
      SELECT id, entity_id, bp, out1, out2, avg(val) AS v, count(id) AS cnt FROM base WHERE out1 IS NOT NULL GROUP BY 1,2,3,4,5
      UNION ALL
      SELECT id, entity_id, bp, out1, NULL::text AS out2, avg(val) AS v, count(id) AS cnt FROM base WHERE out1 IS NOT NULL GROUP BY 1,2,3,4
      UNION ALL
      SELECT id, entity_id, bp, NULL::text AS out1, NULL::text AS out2, avg(val) AS v, count(id) AS cnt FROM base GROUP BY 1,2,3
    )
    SELECT p.p, a.out1, a.out2, avg(a.v), sum(a.cnt), count(DISTINCT a.id), count(DISTINCT a.entity_id)
    FROM periods p LEFT JOIN arms a ON p.p = a.bp
    GROUP BY 1, 2, 3
  $q$;
  q_single text := $q$
    WITH ent_set AS MATERIALIZED (
      SELECT id, kind FROM ents
      WHERE id IN (SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND grp_id IN (1))
        AND region IN ('R1')
    )
    SELECT
      CASE WHEN jsonb_exists(f.doc, 'fixed') THEN x.k1 ELSE m.out_k1 END AS out1,
      CASE WHEN jsonb_exists(f.doc, 'fixed') THEN x.k2 ELSE m.out_k2 END AS out2,
      avg(x.val), count(x.val)
    FROM facts f JOIN ent_set e ON e.id = f.entity_id
    JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8) ON x.val IS NOT NULL
    LEFT JOIN LATERAL (
      SELECT out_k1, out_k2 FROM maps mp
      WHERE COALESCE(mp.scopes, '{}'::int[]) = '{}'::int[]
        AND mp.kind = e.kind AND mp.k1 = x.k1 AND mp.k2 = x.k2
        AND mp.out_k1 IS NOT NULL AND NOT jsonb_exists(f.doc, 'fixed')
      LIMIT 1
    ) m ON true
    WHERE f.deleted_at IS NULL AND f.ts >= '2026-08-01' AND f.ts <= '2026-08-31'
      AND (CASE WHEN jsonb_exists(f.doc, 'fixed') THEN x.k1 ELSE m.out_k1 END) IS NOT NULL
    GROUP BY 1, 2
  $q$;
BEGIN
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, SIFT) ' || q_multi_arm INTO p_def;
  def_txt := p_def::text;

  EXECUTE 'SET LOCAL enable_nestloop = off';
  EXECUTE 'SET LOCAL enable_indexscan = off';
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, SIFT) ' || q_single INTO p_single;

  single_cost := (p_single->0->'Plan'->>'Total Cost')::numeric;
  maps_seq_cost := COALESCE((
    SELECT (el->>'Total Cost')::numeric
    FROM jsonb_array_elements(p_single->0->'Plan'->'Plans') el
    WHERE el->>'Relation Name' = 'maps'
    LIMIT 1
  ), 0);

  IF maps_seq_cost <= 0 THEN
    RAISE EXCEPTION 'FAIL_NO_DEAD_MAPS_SEQ: expected maps Seq Scan node under Sift Aggregate (got %)', maps_seq_cost;
  END IF;
  IF single_cost >= maps_seq_cost THEN
    RAISE EXCEPTION 'FAIL_COST_INFLATION: single_cost=% >= maps_seq_cost=%',
      single_cost, maps_seq_cost;
  END IF;
  IF def_txt NOT LIKE '%Sift Two-Level Aggregate%' THEN
    RAISE EXCEPTION 'FAIL_MULTI_ARM_COST_REFUSAL: multi-arm query declined Sift under default settings';
  END IF;
END $$;

DROP TABLE facts, maps, mem1, ents;
DROP EXTENSION pg_sift;

SELECT 'ok' AS status;
\else
\set QUIET off
SELECT 'skip' AS status;
\endif
