-- Dead left-join lookup probe cost: a 2-arm list_lookup rollup prices the dead
-- lookup child via PostgreSQL's index AM amcostestimate (peeling SubqueryScanPath
-- and LimitPath) and returns the same rows as PostgreSQL.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
SET work_mem = '64MB';
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TEMP TABLE ents (
    id int PRIMARY KEY,
    kind text NOT NULL,
    region text NOT NULL
);

CREATE TEMP TABLE maps (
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

CREATE TEMP TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    doc jsonb NOT NULL
);

INSERT INTO ents
SELECT g, 'k' || (g % 2), CASE WHEN g <= 8 THEN 'R1' ELSE 'R2' END
FROM generate_series(1, 100) g;

INSERT INTO maps
SELECT g, '{}'::int[], 'k' || (g % 2),
       'c' || ((g / 2) % 10), 's' || ((g / 20) % 10),
       'M' || ((g / 2) % 10), 'S' || ((g / 20) % 10)
FROM generate_series(0, 199) g
ON CONFLICT DO NOTHING;

INSERT INTO maps
SELECT 10000 + g, '{}'::int[], 'k' || (g % 2), 'pad_c' || (g % 50), 'pad_s' || g, 'MX', 'SX'
FROM generate_series(1, 2000) g
ON CONFLICT DO NOTHING;

INSERT INTO facts
SELECT g,
       1 + (g % 100),
       date '2026-01-01' + ((g * 240 / 4000)::int % 240),
       NULL,
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object('k1', 'c' || (g % 10), 'k2', 's' || ((g / 10) % 10), 'tag', 'p', 'val', 6.0 + (g % 4)),
               jsonb_build_object('k1', 'c' || ((g + 3) % 10), 'k2', 's' || (((g / 10) + 5) % 10), 'tag', 'q', 'val', 8.0)
           )
       )
FROM generate_series(1, 4000) g;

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

-- 2-arm union query with dead left-join lookup on maps
CREATE TEMP TABLE got AS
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
    WHERE f.deleted_at IS NULL AND f.ts >= '2026-08-01' AND f.ts <= '2026-08-31' AND e.region = 'R1'
),
a1 AS (
    SELECT id, entity_id, out1, out2, avg(val) AS v, count(id) AS cnt
    FROM base WHERE out1 IS NOT NULL GROUP BY 1, 2, 3, 4
),
a2 AS (
    SELECT id, entity_id, out1, NULL::text AS out2, avg(val) AS v, count(id) AS cnt
    FROM base WHERE out1 IS NOT NULL GROUP BY 1, 2, 3
)
SELECT out1, out2, round(avg(v)::numeric, 6) AS avg_v, sum(cnt) AS sum_cnt,
       count(DISTINCT id) AS n_id, count(DISTINCT entity_id) AS n_ent
FROM (SELECT * FROM a1 UNION ALL SELECT * FROM a2) u
GROUP BY 1, 2
ORDER BY 1, 2 NULLS LAST;

SET sift.enable_agg = off;
SET sift.enable_scan = off;
SET sift.enable_col_scan = off;

CREATE TEMP TABLE want AS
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
    WHERE f.deleted_at IS NULL AND f.ts >= '2026-08-01' AND f.ts <= '2026-08-31' AND e.region = 'R1'
),
a1 AS (
    SELECT id, entity_id, out1, out2, avg(val) AS v, count(id) AS cnt
    FROM base WHERE out1 IS NOT NULL GROUP BY 1, 2, 3, 4
),
a2 AS (
    SELECT id, entity_id, out1, NULL::text AS out2, avg(val) AS v, count(id) AS cnt
    FROM base WHERE out1 IS NOT NULL GROUP BY 1, 2, 3
)
SELECT out1, out2, round(avg(v)::numeric, 6) AS avg_v, sum(cnt) AS sum_cnt,
       count(DISTINCT id) AS n_id, count(DISTINCT entity_id) AS n_ent
FROM (SELECT * FROM a1 UNION ALL SELECT * FROM a2) u
GROUP BY 1, 2
ORDER BY 1, 2 NULLS LAST;

SELECT count(*) = 0 AS exact_match
FROM (
    (SELECT * FROM got EXCEPT ALL SELECT * FROM want)
    UNION ALL
    (SELECT * FROM want EXCEPT ALL SELECT * FROM got)
) diff;

DROP TABLE got, want, facts, maps, ents;
DROP EXTENSION pg_sift;
