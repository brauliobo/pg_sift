-- Stored preaggregate granule filter must honor the scope router member mask.
-- Verifies parity against the heap when a routed scope filters a multi-arm
-- list_lookup cohort.
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET sift.progress_notices = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE ents (
    id int PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO ents
SELECT g, 't' || (g % 3)
FROM generate_series(1, 200) g;
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);

CREATE TABLE members (
    scope_id int NOT NULL,
    entity_id int NOT NULL,
    deleted_at timestamptz
);
INSERT INTO members (scope_id, entity_id, deleted_at)
SELECT 1, g, CASE WHEN g <= 10 THEN NULL ELSE now() END
FROM generate_series(1, 20) g;
INSERT INTO members (scope_id, entity_id, deleted_at)
SELECT 2, g, NULL
FROM generate_series(21, 50) g;
CREATE INDEX members_active_idx ON members (entity_id, scope_id) WHERE deleted_at IS NULL;

CREATE TABLE maps (
    id int PRIMARY KEY,
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text,
    scopes int[]
);
INSERT INTO maps (id, kind, k1, k2, out_k1, out_k2, scopes)
SELECT row_number() OVER (), 't' || k, 'a' || a, 'b' || b, 'ok1_' || a, 'ok2_' || b, '{}'::int[]
FROM generate_series(0, 2) k, generate_series(1, 3) a, generate_series(1, 3) b;
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
);
INSERT INTO facts (id, entity_id, ts, deleted_at, doc)
SELECT
    g,
    ((g - 1) % 200) + 1,
    date '2025-01-01' + ((g * 7) % 180),
    NULL,
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'a' || ((g % 3) + 1), 'k2', 'b' || ((g % 3) + 1),
                               'tag', CASE g % 3 WHEN 0 THEN 'p' WHEN 1 THEN 'q' ELSE 'r' END,
                               'val', ((g % 10) + 1)::float8)
        )
    )
FROM generate_series(1, 4000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (
    key_order = 'entity_id, ts',
    paths = 'doc.mapped astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
    preagg = 'off'
);

CREATE INDEX preagg_month ON facts USING sift_preagg (entity_id, date_trunc('month'::text, ts::timestamp without time zone))
WITH (
    base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scopes, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
    granularity = part
) WHERE deleted_at IS NULL;

CREATE INDEX scope_a ON facts USING sift_scope (entity_id, ts)
WITH (base = facts_col, pairs = 'members(entity_id, scope_id) using members_active_idx')
WHERE deleted_at IS NULL;

ANALYZE ents, members, maps, facts;

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.agg_force = on;

CREATE TEMP TABLE res_on ON COMMIT DROP AS
WITH ents_sel AS MATERIALIZED (
    SELECT id, kind FROM ents WHERE id <= 200
),
base AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, f.doc, e.kind
    FROM facts f
    JOIN ents_sel e ON e.id = f.entity_id
    WHERE f.deleted_at IS NULL
      AND f.ts >= '2025-02-01'::date AND f.ts <= '2025-02-28'::date
      AND EXISTS (
          SELECT 1 FROM members m
          WHERE m.entity_id = f.entity_id AND m.scope_id = 1 AND m.deleted_at IS NULL
      )
),
mapped_rows AS NOT MATERIALIZED (
    SELECT b.id, b.entity_id, mo.out_k1, mo.out_k2, mo.tag, mo.val
    FROM base b
    JOIN LATERAL (
        SELECT CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k1 ELSE rm.out_k1 END AS out_k1,
               CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k2 ELSE rm.out_k2 END AS out_k2,
               it.tag, it.val
        FROM LATERAL (
            SELECT k1, k2, tag, val
            FROM jsonb_to_recordset(b.doc['items']) AS it(k1 text, k2 text, tag text, val float8)
            WHERE it.val IS NOT NULL
        ) it
        LEFT JOIN LATERAL (
            SELECT out_k1, out_k2 FROM maps
            WHERE COALESCE(scopes, '{}'::int[]) = '{}'::int[]
              AND out_k1 IS NOT NULL
              AND maps.kind = b.kind AND maps.k1 = it.k1 AND maps.k2 = it.k2
              AND NOT jsonb_exists(b.doc, 'mapped')
            LIMIT 1
        ) rm ON true
    ) mo ON true
),
arms AS (
    SELECT id, entity_id, out_k1, out_k2, avg(val) AS val, count(id) AS n_cnt
    FROM mapped_rows WHERE out_k1 IS NOT NULL AND out_k2 IS NOT NULL
    GROUP BY id, entity_id, out_k1, out_k2
    UNION ALL
    SELECT id, entity_id, NULL::text AS out_k1, NULL::text AS out_k2, avg(val) AS val, count(id) AS n_cnt
    FROM mapped_rows
    GROUP BY id, entity_id
)
SELECT coalesce(out_k1, 'all') AS k1, out_k2 AS k2,
       round(avg(val)::numeric, 6) AS avg_v,
       sum(n_cnt)::bigint AS sum_n,
       count(DISTINCT id)::bigint AS n_facts,
       count(DISTINCT entity_id)::bigint AS n_ents
FROM arms
GROUP BY out_k1, out_k2
ORDER BY 1, 2 NULLS FIRST;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;

CREATE TEMP TABLE res_off ON COMMIT DROP AS
WITH ents_sel AS MATERIALIZED (
    SELECT id, kind FROM ents WHERE id <= 200
),
base AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, f.doc, e.kind
    FROM facts f
    JOIN ents_sel e ON e.id = f.entity_id
    WHERE f.deleted_at IS NULL
      AND f.ts >= '2025-02-01'::date AND f.ts <= '2025-02-28'::date
      AND EXISTS (
          SELECT 1 FROM members m
          WHERE m.entity_id = f.entity_id AND m.scope_id = 1 AND m.deleted_at IS NULL
      )
),
mapped_rows AS NOT MATERIALIZED (
    SELECT b.id, b.entity_id, mo.out_k1, mo.out_k2, mo.tag, mo.val
    FROM base b
    JOIN LATERAL (
        SELECT CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k1 ELSE rm.out_k1 END AS out_k1,
               CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k2 ELSE rm.out_k2 END AS out_k2,
               it.tag, it.val
        FROM LATERAL (
            SELECT k1, k2, tag, val
            FROM jsonb_to_recordset(b.doc['items']) AS it(k1 text, k2 text, tag text, val float8)
            WHERE it.val IS NOT NULL
        ) it
        LEFT JOIN LATERAL (
            SELECT out_k1, out_k2 FROM maps
            WHERE COALESCE(scopes, '{}'::int[]) = '{}'::int[]
              AND out_k1 IS NOT NULL
              AND maps.kind = b.kind AND maps.k1 = it.k1 AND maps.k2 = it.k2
              AND NOT jsonb_exists(b.doc, 'mapped')
            LIMIT 1
        ) rm ON true
    ) mo ON true
),
arms AS (
    SELECT id, entity_id, out_k1, out_k2, avg(val) AS val, count(id) AS n_cnt
    FROM mapped_rows WHERE out_k1 IS NOT NULL AND out_k2 IS NOT NULL
    GROUP BY id, entity_id, out_k1, out_k2
    UNION ALL
    SELECT id, entity_id, NULL::text AS out_k1, NULL::text AS out_k2, avg(val) AS val, count(id) AS n_cnt
    FROM mapped_rows
    GROUP BY id, entity_id
)
SELECT coalesce(out_k1, 'all') AS k1, out_k2 AS k2,
       round(avg(val)::numeric, 6) AS avg_v,
       sum(n_cnt)::bigint AS sum_n,
       count(DISTINCT id)::bigint AS n_facts,
       count(DISTINCT entity_id)::bigint AS n_ents
FROM arms
GROUP BY out_k1, out_k2
ORDER BY 1, 2 NULLS FIRST;

SELECT count(*) AS diff_cnt
FROM (
    (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
    UNION ALL
    (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)
) d;

COMMIT;

DROP TABLE facts, maps, members, ents;
