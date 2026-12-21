\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
SET max_parallel_maintenance_workers = 0;

CREATE SCHEMA rawc_keep;
SET search_path = rawc_keep, public;

-- A list_lookup sift_preagg built over a well-compressed sift_col base must
-- keep SEC_LOOKUP_RAW_CUBE within the raw_cap memory budget so the first
-- lookup-table UPDATE + sift.maintain remaps from the raw cube without
-- rescanning base granules.

BEGIN;
CREATE TABLE ents_rawc (
    id int PRIMARY KEY,
    kind text NOT NULL
);

CREATE TABLE maps_rawc (
    id serial PRIMARY KEY,
    ent_kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text,
    sub_ids int[]
);
CREATE UNIQUE INDEX maps_rawc_uniq ON maps_rawc (COALESCE(sub_ids, '{}'::int[]), ent_kind, k1, k2);

CREATE TABLE facts_rawc (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    src_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    updated_at timestamptz NOT NULL DEFAULT now(),
    m jsonb,
    doc jsonb
);

INSERT INTO ents_rawc
SELECT g, CASE WHEN g <= 40 THEN 'kindA' ELSE 'kindB' END
FROM generate_series(1, 80) g;

INSERT INTO maps_rawc (ent_kind, k1, k2, out_k1, out_k2, sub_ids)
SELECT k, 'k1_' || i, 'k2_' || (i % 2), 'ok1_' || (i % 4), 'ok2_' || (i % 2), '{}'::int[]
FROM (VALUES ('kindA'), ('kindB')) AS kinds(k),
     generate_series(0, 9) i;

INSERT INTO facts_rawc (id, entity_id, src_id, ts, m, doc)
SELECT g,
       ((g - 1) % 80) + 1,
       ((g - 1) % 4) + 1,
       DATE '2025-01-01' + ((g - 1) % 360),
       jsonb_build_object('m1', (g % 10) + 1.0, 'm2', ((g * 3) % 10) + 1.0),
       jsonb_strip_nulls(jsonb_build_object(
           'mapped', CASE WHEN g % 20 = 0 THEN '1' ELSE NULL END,
           'items', jsonb_build_array(
               jsonb_build_object(
                   'k1', 'k1_' || (((g - 1) % 80) / 10),
                   'k2', 'k2_' || ((((g - 1) % 80) / 10) % 2),
                   'tag', CASE WHEN g % 3 = 0 THEN 'p' WHEN g % 3 = 1 THEN 'q' ELSE 'r' END,
                   'val', (g % 10) + 1.0
               )
           )
       ))
-- 80000 rows: size needed for a well-compressed base so SEC_LOOKUP_RAW_CUBE stays within raw_cap
FROM generate_series(1, 80000) g;

CREATE INDEX ents_rawc_col ON ents_rawc USING sift_col (id, kind) WITH (track_changes = 'id');
CREATE INDEX maps_rawc_jrnl ON maps_rawc USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX facts_rawc_col ON facts_rawc USING sift_col (id, entity_id, src_id, ts, deleted_at, updated_at, m, doc)
    WITH (
        key_order = 'entity_id, ts',
        paths = 'm.* float8, doc.mapped astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
        preagg = 'basic'
    );

CREATE INDEX preagg_month_rawc ON facts_rawc USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
    WITH (
        base = 'facts_rawc_col',
        unnest = 'doc.items',
        dims = 'out_k1, out_k2',
        measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
        element_enum = 'tag',
        list_lookup = 'entity_id -> ents_rawc(id, kind) | maps_rawc(ent_kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(sub_ids, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
        granularity = 'part'
    ) WHERE deleted_at IS NULL;
COMMIT;

VACUUM ANALYZE facts_rawc, ents_rawc, maps_rawc;

CREATE TEMP TABLE rawc_metrics (r_delta1 bigint, r_delta2 bigint, st1 text, st2 text);
UPDATE maps_rawc SET out_k1 = 'ok1_remap_new' WHERE ent_kind = 'kindA' AND k1 = 'k1_0';

DO $$
DECLARE
    r0 bigint;
    r1 bigint;
    r2 bigint;
    st1 text;
    st2 text;
BEGIN
    SELECT COALESCE((SELECT value FROM sift.stats() WHERE name = 'base_rows_rescanned'), 0) INTO r0;
    SELECT status INTO st1 FROM sift.maintain('preagg_month_rawc');
    SELECT COALESCE((SELECT value FROM sift.stats() WHERE name = 'base_rows_rescanned'), 0) INTO r1;

    UPDATE maps_rawc SET out_k1 = 'ok1_remap_v2' WHERE ent_kind = 'kindA' AND k1 = 'k1_0';
    SELECT status INTO st2 FROM sift.maintain('preagg_month_rawc');
    SELECT COALESCE((SELECT value FROM sift.stats() WHERE name = 'base_rows_rescanned'), 0) INTO r2;

    INSERT INTO rawc_metrics VALUES (r1 - r0, r2 - r1, st1, st2);
END $$;

BEGIN ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT date_trunc('month', f.ts::timestamp) AS mo,
       CASE WHEN f.doc ? 'mapped' THEN elem->>'k1' ELSE mp.out_k1 END AS ok1,
       CASE WHEN f.doc ? 'mapped' THEN elem->>'k2' ELSE mp.out_k2 END AS ok2,
       count(*) FILTER (WHERE elem->>'tag' = 'p')::bigint AS cp,
       count((elem->>'val')::float8)::bigint AS cnt,
       round(sum((elem->>'val')::float8)::numeric, 4) AS s
FROM facts_rawc f
JOIN ents_rawc e ON e.id = f.entity_id
CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') AS elem
LEFT JOIN maps_rawc mp ON mp.ent_kind = e.kind AND mp.k1 = elem->>'k1' AND mp.k2 = elem->>'k2'
                      AND COALESCE(mp.sub_ids, '{}'::int[]) = '{}'::int[] AND mp.out_k1 IS NOT NULL
WHERE f.deleted_at IS NULL AND (f.doc ? 'mapped' OR mp.out_k1 IS NOT NULL)
GROUP BY 1,2,3;

SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT date_trunc('month', f.ts::timestamp) AS mo,
       CASE WHEN f.doc ? 'mapped' THEN elem->>'k1' ELSE mp.out_k1 END AS ok1,
       CASE WHEN f.doc ? 'mapped' THEN elem->>'k2' ELSE mp.out_k2 END AS ok2,
       count(*) FILTER (WHERE elem->>'tag' = 'p')::bigint AS cp,
       count((elem->>'val')::float8)::bigint AS cnt,
       round(sum((elem->>'val')::float8)::numeric, 4) AS s
FROM facts_rawc f
JOIN ents_rawc e ON e.id = f.entity_id
CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') AS elem
LEFT JOIN maps_rawc mp ON mp.ent_kind = e.kind AND mp.k1 = elem->>'k1' AND mp.k2 = elem->>'k2'
                      AND COALESCE(mp.sub_ids, '{}'::int[]) = '{}'::int[] AND mp.out_k1 IS NOT NULL
WHERE f.deleted_at IS NULL AND (f.doc ? 'mapped' OR mp.out_k1 IS NOT NULL)
GROUP BY 1,2,3;

SELECT 'parity_diff', count(*)
FROM ((TABLE res_on EXCEPT ALL TABLE res_off) UNION ALL (TABLE res_off EXCEPT ALL TABLE res_on)) x;
COMMIT;

SELECT st1, st2, r_delta1, r_delta2 FROM rawc_metrics;

DROP TABLE rawc_metrics;
DROP SCHEMA rawc_keep CASCADE;
DROP EXTENSION pg_sift;
