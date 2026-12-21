-- Multi-month mid-month windows combine preagg_month (interior full months)
-- with preagg_day (boundary days) on plain row and two-level engines.

SET sift.test_create_format1 = off;
LOAD 'pg_sift';
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET enable_nestloop = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;

CREATE TEMP TABLE ents (id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO ents SELECT g, 't' || (g % 3) FROM generate_series(1, 100) g;
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);

CREATE TEMP TABLE maps (
    id int PRIMARY KEY,
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text,
    scopes int[]
);
INSERT INTO maps (id, kind, k1, k2, out_k1, out_k2, scopes)
SELECT row_number() OVER (), 't' || k, 'raw_c' || c, 'raw_s' || s, 'cat' || c, 'sub' || s, '{}'::int[]
FROM generate_series(0, 2) k, generate_series(1, 4) c, generate_series(1, 3) s;
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

CREATE TEMP TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    src_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
);

INSERT INTO facts (id, entity_id, src_id, ts, deleted_at, doc)
SELECT
    g,
    ((g - 1) % 100) + 1,
    ((g - 1) % 4) + 1,
    date '2025-01-01' + ((g * 7) % 450),
    NULL,
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'raw_c' || ((g % 4) + 1), 'k2', 'raw_s' || ((g % 3) + 1),
                               'tag', CASE g % 2 WHEN 0 THEN 'p' ELSE 'q' END,
                               'val', ((g % 10) + 1)::float8)
        )
    )
FROM generate_series(1, 8000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, src_id, ts, deleted_at, doc)
WITH (
    key_order = 'entity_id, ts',
    paths = 'doc.mapped astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
    preagg = 'off'
);

CREATE INDEX preagg_row_month ON facts USING sift_preagg (entity_id, date_trunc('month'::text, ts::timestamp without time zone), src_id)
WITH (base = facts_col, measures = 'count(*), sum(src_id)', granularity = part)
WHERE deleted_at IS NULL;

CREATE INDEX preagg_row_day ON facts USING sift_preagg (entity_id, ts, src_id)
WITH (base = facts_col, measures = 'count(*), sum(src_id)', granularity = granule)
WHERE deleted_at IS NULL;

CREATE INDEX preagg_items_month ON facts USING sift_preagg (entity_id, date_trunc('month'::text, ts::timestamp without time zone))
WITH (
    base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scopes, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
    granularity = part
) WHERE deleted_at IS NULL;

CREATE INDEX preagg_items_day ON facts USING sift_preagg (entity_id, ts)
WITH (
    base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scopes, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
    granularity = granule
) WHERE deleted_at IS NULL;

ANALYZE ents, maps, facts;

CREATE TEMP TABLE _metrics (
    case_name text,
    month_scans bigint,
    day_scans bigint
);

-- 1. Plain row preagg mid-12m
CREATE TEMP TABLE _row_on AS
SELECT src_id, count(*) AS cnt, sum(src_id) AS s
FROM facts WHERE deleted_at IS NULL AND ts >= '2025-02-15' AND ts <= '2026-02-14'
GROUP BY src_id;

SELECT pg_stat_force_next_flush();
INSERT INTO _metrics
SELECT 'row/mid-12m',
       pg_stat_get_numscans('preagg_row_month'::regclass),
       pg_stat_get_numscans('preagg_row_day'::regclass);

-- 2. Two-level list-lookup preagg mid-12m
CREATE TEMP TABLE _two_on AS
WITH ents_sel AS MATERIALIZED (SELECT id, kind FROM ents WHERE id <= 60),
base AS (
    SELECT f.id, f.entity_id, f.doc, e.kind
    FROM facts f JOIN ents_sel e ON e.id = f.entity_id
    WHERE f.deleted_at IS NULL AND f.ts >= '2025-02-15' AND f.ts <= '2026-02-14'
),
mapped AS (
    SELECT b.id, b.entity_id,
           CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k1 ELSE m.out_k1 END AS out_k1,
           CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k2 ELSE m.out_k2 END AS out_k2,
           it.tag, it.val
    FROM base b
    CROSS JOIN LATERAL (
        SELECT k1, k2, tag, val
        FROM jsonb_to_recordset(b.doc -> 'items') AS it(k1 text, k2 text, tag text, val float8)
        WHERE val IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
        SELECT out_k1, out_k2 FROM maps m
        WHERE COALESCE(m.scopes, '{}'::int[]) = '{}'::int[]
          AND m.out_k1 IS NOT NULL
          AND m.kind = b.kind AND m.k1 = it.k1 AND m.k2 = it.k2
          AND NOT jsonb_exists(b.doc, 'mapped')
        LIMIT 1
    ) m ON true
),
arms AS (
    SELECT id, entity_id, out_k1, out_k2, avg(val) AS val,
           count(id) FILTER (WHERE tag = 'p') AS p_cnt, count(id) AS cnt
    FROM mapped WHERE out_k1 IS NOT NULL
    GROUP BY id, entity_id, out_k1, out_k2
    UNION ALL
    SELECT id, entity_id, out_k1, NULL::text AS out_k2, avg(val) AS val,
           count(id) FILTER (WHERE tag = 'p') AS p_cnt, count(id) AS cnt
    FROM mapped WHERE out_k1 IS NOT NULL
    GROUP BY id, entity_id, out_k1
    UNION ALL
    SELECT id, entity_id, NULL::text AS out_k1, NULL::text AS out_k2, avg(val) AS val,
           count(id) FILTER (WHERE tag = 'p') AS p_cnt, count(id) AS cnt
    FROM mapped
    GROUP BY id, entity_id
)
SELECT coalesce(out_k1, 'all') AS k1, coalesce(out_k2, '') AS k2,
       round(avg(val)::numeric, 6) AS avg_v,
       sum(p_cnt) AS p_cnt, sum(cnt) AS cnt, count(distinct id) AS nf
FROM arms GROUP BY out_k1, out_k2;

SELECT pg_stat_force_next_flush();
INSERT INTO _metrics
SELECT 'two/mid-12m',
       pg_stat_get_numscans('preagg_items_month'::regclass),
       pg_stat_get_numscans('preagg_items_day'::regclass);

-- Parity reference with sift off
SET sift.enable_agg = off;
SET sift.enable_scan = off;
SET sift.enable_col_scan = off;

CREATE TEMP TABLE _row_off AS
SELECT src_id, count(*) AS cnt, sum(src_id) AS s
FROM facts WHERE deleted_at IS NULL AND ts >= '2025-02-15' AND ts <= '2026-02-14'
GROUP BY src_id;

CREATE TEMP TABLE _two_off AS
WITH ents_sel AS MATERIALIZED (SELECT id, kind FROM ents WHERE id <= 60),
base AS (
    SELECT f.id, f.entity_id, f.doc, e.kind
    FROM facts f JOIN ents_sel e ON e.id = f.entity_id
    WHERE f.deleted_at IS NULL AND f.ts >= '2025-02-15' AND f.ts <= '2026-02-14'
),
mapped AS (
    SELECT b.id, b.entity_id,
           CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k1 ELSE m.out_k1 END AS out_k1,
           CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k2 ELSE m.out_k2 END AS out_k2,
           it.tag, it.val
    FROM base b
    CROSS JOIN LATERAL (
        SELECT k1, k2, tag, val
        FROM jsonb_to_recordset(b.doc -> 'items') AS it(k1 text, k2 text, tag text, val float8)
        WHERE val IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
        SELECT out_k1, out_k2 FROM maps m
        WHERE COALESCE(m.scopes, '{}'::int[]) = '{}'::int[]
          AND m.out_k1 IS NOT NULL
          AND m.kind = b.kind AND m.k1 = it.k1 AND m.k2 = it.k2
          AND NOT jsonb_exists(b.doc, 'mapped')
        LIMIT 1
    ) m ON true
),
arms AS (
    SELECT id, entity_id, out_k1, out_k2, avg(val) AS val,
           count(id) FILTER (WHERE tag = 'p') AS p_cnt, count(id) AS cnt
    FROM mapped WHERE out_k1 IS NOT NULL
    GROUP BY id, entity_id, out_k1, out_k2
    UNION ALL
    SELECT id, entity_id, out_k1, NULL::text AS out_k2, avg(val) AS val,
           count(id) FILTER (WHERE tag = 'p') AS p_cnt, count(id) AS cnt
    FROM mapped WHERE out_k1 IS NOT NULL
    GROUP BY id, entity_id, out_k1
    UNION ALL
    SELECT id, entity_id, NULL::text AS out_k1, NULL::text AS out_k2, avg(val) AS val,
           count(id) FILTER (WHERE tag = 'p') AS p_cnt, count(id) AS cnt
    FROM mapped
    GROUP BY id, entity_id
)
SELECT coalesce(out_k1, 'all') AS k1, coalesce(out_k2, '') AS k2,
       round(avg(val)::numeric, 6) AS avg_v,
       sum(p_cnt) AS p_cnt, sum(cnt) AS cnt, count(distinct id) AS nf
FROM arms GROUP BY out_k1, out_k2;

RESET sift.enable_agg;
RESET sift.enable_scan;
RESET sift.enable_col_scan;

SELECT
    (SELECT count(*) FROM ((SELECT * FROM _row_on EXCEPT ALL SELECT * FROM _row_off) UNION ALL (SELECT * FROM _row_off EXCEPT ALL SELECT * FROM _row_on)) d) AS d_row_mid,
    (SELECT count(*) FROM ((SELECT * FROM _two_on EXCEPT ALL SELECT * FROM _two_off) UNION ALL (SELECT * FROM _two_off EXCEPT ALL SELECT * FROM _two_on)) d) AS d_two_mid;

SELECT case_name, (month_scans >= 1) AS used_month, (day_scans >= 1) AS used_day
FROM _metrics
ORDER BY case_name;
