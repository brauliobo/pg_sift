-- Declared list_lookup preagg per_fact rollup cubes survive into elision
-- even when mean facts per rollup cell is below 2 and raw bytes exceed 64 KB.
SET sift.test_create_format1 = off;
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;

CREATE TABLE ents (
  id int PRIMARY KEY,
  kind text NOT NULL,
  region text NOT NULL
);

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
CREATE INDEX maps_map_idx ON maps (kind, k1, k2)
  WHERE COALESCE(scopes, '{}'::int[]) = '{}'::int[] AND out_k1 IS NOT NULL;
CREATE INDEX maps_journal ON maps USING sift_col (id) WITH (track_changes = id);
CREATE INDEX ents_col ON ents USING sift_col (id, kind, region) WITH (track_changes = id);

CREATE TABLE facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  ts date NOT NULL,
  deleted_at timestamp,
  doc jsonb NOT NULL
);

INSERT INTO ents
SELECT g, 'k0', 'R1'
FROM generate_series(1, 200) g;

INSERT INTO maps
SELECT g, '{}'::int[], 'k0', 'c' || (g / 2), 's' || (g % 2), 'M' || (g / 2), 'S' || (g % 2)
FROM generate_series(0, 19) g;

INSERT INTO facts
SELECT g,
       1 + (g % 200),
       date '2025-11-01' + (((g / 200) % 10) * 30),
       NULL,
       jsonb_build_object(
         'items', jsonb_build_array(
           jsonb_build_object('k1', 'c' || ((g / 2) % 10), 'k2', 's0', 'tag', 'p', 'val', 7.0),
           jsonb_build_object('k1', 'c' || ((g / 2) % 10), 'k2', 's1', 'tag', 'q', 'val', 9.0)
         )
       )
FROM generate_series(1, 3000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
  WITH (key_order = 'entity_id, ts',
        paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
        preagg = basic);

CREATE INDEX facts_month ON facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
  WITH (base = facts_col,
        unnest = 'doc.items',
        dims = 'out_k1, out_k2',
        measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
        element_enum = tag,
        list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scopes, ''{}''::int[]) = ''{}''::int[] AND out_k1 IS NOT NULL bypass doc.fixed',
        granularity = part)
  WHERE deleted_at IS NULL;

VACUUM ANALYZE ents, maps, facts;

DO $$
DECLARE
  p_arm1 jsonb;
  p_arm2 jsonb;
  p_2arm jsonb;
  g1 int; g2 int; g12 int; s12 int; st12 int;
  q_arm1 text := $q$
    WITH base AS NOT MATERIALIZED (
      SELECT f.id, f.entity_id,
        CASE WHEN jsonb_exists(f.doc, 'fixed') THEN x.k1 ELSE m.out_k1 END AS out1,
        CASE WHEN jsonb_exists(f.doc, 'fixed') THEN x.k2 ELSE m.out_k2 END AS out2,
        x.tag, x.val
      FROM facts f JOIN ents e ON e.id = f.entity_id
      JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8) ON x.val IS NOT NULL
      LEFT JOIN LATERAL (
        SELECT out_k1, out_k2 FROM maps mp
        WHERE COALESCE(mp.scopes, '{}'::int[]) = '{}'::int[]
          AND mp.kind = e.kind AND mp.k1 = x.k1 AND mp.k2 = x.k2
          AND mp.out_k1 IS NOT NULL AND NOT jsonb_exists(f.doc, 'fixed')
        LIMIT 1
      ) m ON true
      WHERE f.deleted_at IS NULL AND f.ts >= '2026-07-01' AND f.ts <= '2026-08-31' AND e.region = 'R1'
    ),
    arms AS (
      SELECT id, entity_id, out1, out2, avg(val) AS v, count(id) AS cnt
      FROM base WHERE out1 IS NOT NULL GROUP BY 1, 2, 3, 4
    )
    SELECT out1, out2, avg(v), sum(cnt) FROM arms GROUP BY 1, 2
  $q$;
  q_arm2 text := $q$
    WITH base AS NOT MATERIALIZED (
      SELECT f.id, f.entity_id,
        CASE WHEN jsonb_exists(f.doc, 'fixed') THEN x.k1 ELSE m.out_k1 END AS out1,
        CASE WHEN jsonb_exists(f.doc, 'fixed') THEN x.k2 ELSE m.out_k2 END AS out2,
        x.tag, x.val
      FROM facts f JOIN ents e ON e.id = f.entity_id
      JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8) ON x.val IS NOT NULL
      LEFT JOIN LATERAL (
        SELECT out_k1, out_k2 FROM maps mp
        WHERE COALESCE(mp.scopes, '{}'::int[]) = '{}'::int[]
          AND mp.kind = e.kind AND mp.k1 = x.k1 AND mp.k2 = x.k2
          AND mp.out_k1 IS NOT NULL AND NOT jsonb_exists(f.doc, 'fixed')
        LIMIT 1
      ) m ON true
      WHERE f.deleted_at IS NULL AND f.ts >= '2026-07-01' AND f.ts <= '2026-08-31' AND e.region = 'R1'
    ),
    arms AS (
      SELECT id, entity_id, out1, NULL::text AS out2, avg(val) AS v, count(id) AS cnt
      FROM base WHERE out1 IS NOT NULL GROUP BY 1, 2, 3
    )
    SELECT out1, out2, avg(v), sum(cnt) FROM arms GROUP BY 1, 2
  $q$;
  q_2arm text := $q$
    WITH base AS NOT MATERIALIZED (
      SELECT f.id, f.entity_id,
        CASE WHEN jsonb_exists(f.doc, 'fixed') THEN x.k1 ELSE m.out_k1 END AS out1,
        CASE WHEN jsonb_exists(f.doc, 'fixed') THEN x.k2 ELSE m.out_k2 END AS out2,
        x.tag, x.val
      FROM facts f JOIN ents e ON e.id = f.entity_id
      JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8) ON x.val IS NOT NULL
      LEFT JOIN LATERAL (
        SELECT out_k1, out_k2 FROM maps mp
        WHERE COALESCE(mp.scopes, '{}'::int[]) = '{}'::int[]
          AND mp.kind = e.kind AND mp.k1 = x.k1 AND mp.k2 = x.k2
          AND mp.out_k1 IS NOT NULL AND NOT jsonb_exists(f.doc, 'fixed')
        LIMIT 1
      ) m ON true
      WHERE f.deleted_at IS NULL AND f.ts >= '2026-07-01' AND f.ts <= '2026-08-31' AND e.region = 'R1'
    ),
    arms AS (
      SELECT id, entity_id, out1, out2, avg(val) AS v, count(id) AS cnt
      FROM base WHERE out1 IS NOT NULL GROUP BY 1, 2, 3, 4
      UNION ALL
      SELECT id, entity_id, out1, NULL::text AS out2, avg(val) AS v, count(id) AS cnt
      FROM base WHERE out1 IS NOT NULL GROUP BY 1, 2, 3
    )
    SELECT out1, out2, avg(v), sum(cnt) FROM arms GROUP BY 1, 2
  $q$;
BEGIN
  IF current_setting('server_version_num')::int < 180000 THEN
    RETURN;
  END IF;

  EXECUTE 'SET LOCAL enable_nestloop = off';
  EXECUTE 'SET LOCAL enable_indexscan = off';

  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, SIFT) ' || q_arm1 INTO p_arm1;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, SIFT) ' || q_arm2 INTO p_arm2;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, SIFT) ' || q_2arm INTO p_2arm;

  g1   := COALESCE((p_arm1->0->'Plan'->>'Pre-Aggregated Granules')::int, 0);
  g2   := COALESCE((p_arm2->0->'Plan'->>'Pre-Aggregated Granules')::int, 0);
  g12  := COALESCE((p_2arm->0->'Plan'->>'Pre-Aggregated Granules')::int, 0);
  s12  := COALESCE((p_2arm->0->'Plan'->>'Stored Preaggregate Arms')::int, 0);
  st12 := COALESCE((p_2arm->0->'Plan'->>'Streamed Arms')::int, 0);

  IF g1 < 1 OR g2 < 1 OR g12 < 2 OR s12 < 2 OR st12 > 0 THEN
    RAISE EXCEPTION 'per_fact rollup cube missing: arm1=%, arm2=%, 2arm=%, stored=%, streamed=%',
      g1, g2, g12, s12, st12;
  END IF;
END $$;

DROP TABLE facts, maps, ents;
DROP EXTENSION pg_sift;
