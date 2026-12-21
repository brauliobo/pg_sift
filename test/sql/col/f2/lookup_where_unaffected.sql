\set ON_ERROR_STOP on
\pset pager off
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_walinspect;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.enable_agg = on;
SET sift.test_create_format1 = off;

-- Unrelated column UPDATE on the lookup table when list_lookup has a WHERE
-- predicate must remain unaffected in sift.maintain() (0 WAL writes, 0 lookup
-- cache misses) and keep exact parity; a related column UPDATE must refresh.

BEGIN;
DROP TABLE IF EXISTS facts_ucol CASCADE;
DROP TABLE IF EXISTS maps_ucol CASCADE;
DROP TABLE IF EXISTS ents_ucol CASCADE;

CREATE TABLE ents_ucol (
    id int PRIMARY KEY,
    kind text NOT NULL,
    label text NOT NULL
);

CREATE TABLE maps_ucol (
    id serial PRIMARY KEY,
    ent_kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text,
    sub_ids int[],
    extra int NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX maps_ucol_uniq ON maps_ucol (COALESCE(sub_ids, '{}'::int[]), ent_kind, k1, k2);

CREATE TABLE facts_ucol (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb
);

INSERT INTO ents_ucol
SELECT g, CASE WHEN g <= 10 THEN 'kindA' ELSE 'kindB' END, 'ent_' || g
FROM generate_series(1, 20) g;

INSERT INTO maps_ucol (ent_kind, k1, k2, out_k1, out_k2, sub_ids)
SELECT k, 'k1_' || i, 'k2_' || (i % 2), 'ok1_' || (i % 3), 'ok2_' || (i % 2), '{}'::int[]
FROM (VALUES ('kindA'), ('kindB')) AS kinds(k),
     generate_series(0, 3) i;

INSERT INTO facts_ucol (id, entity_id, ts, doc)
SELECT g,
       ((g - 1) % 20) + 1,
       DATE '2025-01-01' + ((g - 1) % 90),
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object(
                   'k1', 'k1_' || (((g - 1) % 20) % 4),
                   'k2', 'k2_' || ((((g - 1) % 20) % 4) % 2),
                   'tag', CASE WHEN g % 2 = 0 THEN 'p' ELSE 'q' END,
                   'val', (g % 10) + 1.0
               )
           )
       )
FROM generate_series(1, 4000) g;

CREATE INDEX ents_ucol_col ON ents_ucol USING sift_col (id, kind, label) WITH (track_changes = 'id');
CREATE INDEX maps_ucol_jrnl ON maps_ucol USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX facts_ucol_col ON facts_ucol USING sift_col (id, entity_id, ts, deleted_at, doc)
    WITH (
        key_order = 'entity_id, ts',
        paths = 'doc.mapped astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
        preagg = 'basic'
    );

CREATE INDEX preagg_month_ucol ON facts_ucol USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
    WITH (
        base = 'facts_ucol_col',
        unnest = 'doc.items',
        dims = 'out_k1, out_k2',
        measures = 'avg(val), count(val), per_fact',
        element_enum = 'tag',
        list_lookup = 'entity_id -> ents_ucol(id, kind) | maps_ucol(ent_kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(sub_ids, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
        granularity = 'part'
    ) WHERE deleted_at IS NULL;
COMMIT;

VACUUM ANALYZE facts_ucol, ents_ucol, maps_ucol;

-- Control: unrelated column UPDATE on ents_ucol writes 0 WAL bytes in sift.maintain
UPDATE ents_ucol SET label = 'ent_1_renamed' WHERE id = 1;
DO $$
DECLARE
    lsn0 pg_lsn;
    lsn1 pg_lsn;
    wal_ent bigint;
    st text;
BEGIN
    lsn0 := pg_current_wal_insert_lsn();
    SELECT status INTO st FROM sift.maintain('preagg_month_ucol');
    lsn1 := pg_current_wal_insert_lsn();
    IF lsn1 > lsn0 THEN
        SELECT COALESCE(sum(combined_size), 0) INTO wal_ent
        FROM pg_get_wal_stats(lsn0, lsn1)
        WHERE "resource_manager/record_type" = 'Generic';
    ELSE
        wal_ent := 0;
    END IF;
    IF st <> 'done' OR wal_ent <> 0 THEN
        RAISE EXCEPTION 'control ents_ucol.label update unexpectedly wrote % WAL bytes (status=%)', wal_ent, st;
    END IF;
END $$;

-- Unrelated column UPDATE on maps_ucol (extra is not in key, output, or WHERE)
UPDATE maps_ucol SET extra = extra + 1 WHERE ent_kind = 'kindA' AND k1 = 'k1_0';

-- Verify bidirectional parity
BEGIN ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT date_trunc('month', f.ts::timestamp) AS mo, mp.out_k1, mp.out_k2,
       count((elem->>'val')::float8)::bigint AS cnt,
       round(sum((elem->>'val')::float8)::numeric, 4) AS s
FROM facts_ucol f
JOIN ents_ucol e ON e.id = f.entity_id
CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') AS elem
JOIN maps_ucol mp ON mp.ent_kind = e.kind AND mp.k1 = elem->>'k1' AND mp.k2 = elem->>'k2'
                 AND COALESCE(mp.sub_ids, '{}'::int[]) = '{}'::int[] AND mp.out_k1 IS NOT NULL
WHERE f.deleted_at IS NULL
GROUP BY 1,2,3;

SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT date_trunc('month', f.ts::timestamp) AS mo, mp.out_k1, mp.out_k2,
       count((elem->>'val')::float8)::bigint AS cnt,
       round(sum((elem->>'val')::float8)::numeric, 4) AS s
FROM facts_ucol f
JOIN ents_ucol e ON e.id = f.entity_id
CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') AS elem
JOIN maps_ucol mp ON mp.ent_kind = e.kind AND mp.k1 = elem->>'k1' AND mp.k2 = elem->>'k2'
                 AND COALESCE(mp.sub_ids, '{}'::int[]) = '{}'::int[] AND mp.out_k1 IS NOT NULL
WHERE f.deleted_at IS NULL
GROUP BY 1,2,3;

DO $$
DECLARE d int;
BEGIN
    SELECT count(*) INTO d FROM ((TABLE res_on EXCEPT ALL TABLE res_off) UNION ALL (TABLE res_off EXCEPT ALL TABLE res_on)) x;
    IF d <> 0 THEN RAISE EXCEPTION 'parity mismatch: % rows', d; END IF;
END $$;
COMMIT;

-- Assert sift.maintain('preagg_month_ucol') performs 0 WAL writes and 0 lookup cache rebuilds
DO $$
DECLARE
    lsn0 pg_lsn;
    lsn1 pg_lsn;
    wal_map bigint;
    miss0 bigint;
    miss1 bigint;
    st text;
BEGIN
    SELECT COALESCE((SELECT value FROM sift.stats() WHERE name = 'lookup_cache_misses'), 0) INTO miss0;
    lsn0 := pg_current_wal_insert_lsn();
    SELECT status INTO st FROM sift.maintain('preagg_month_ucol');
    lsn1 := pg_current_wal_insert_lsn();
    SELECT COALESCE((SELECT value FROM sift.stats() WHERE name = 'lookup_cache_misses'), 0) INTO miss1;
    IF lsn1 > lsn0 THEN
        SELECT COALESCE(sum(combined_size), 0) INTO wal_map
        FROM pg_get_wal_stats(lsn0, lsn1)
        WHERE "resource_manager/record_type" = 'Generic';
    ELSE
        wal_map := 0;
    END IF;

    IF st <> 'done' OR wal_map <> 0 OR (miss1 - miss0) <> 0 THEN
        RAISE EXCEPTION 'unrelated maps_ucol.extra update triggered derived refresh: wal_bytes=%, lookup_cache_misses_delta=%, status=%',
            wal_map, (miss1 - miss0), st;
    END IF;
END $$;

-- Related column UPDATE on maps_ucol must refresh and preserve parity
UPDATE maps_ucol SET out_k1 = 'ok1_9' WHERE ent_kind = 'kindA' AND k1 = 'k1_0';
SELECT status FROM sift.maintain('preagg_month_ucol');

BEGIN ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE res_on2 ON COMMIT DROP AS
SELECT date_trunc('month', f.ts::timestamp) AS mo, mp.out_k1, mp.out_k2,
       count((elem->>'val')::float8)::bigint AS cnt,
       round(sum((elem->>'val')::float8)::numeric, 4) AS s
FROM facts_ucol f
JOIN ents_ucol e ON e.id = f.entity_id
CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') AS elem
JOIN maps_ucol mp ON mp.ent_kind = e.kind AND mp.k1 = elem->>'k1' AND mp.k2 = elem->>'k2'
                 AND COALESCE(mp.sub_ids, '{}'::int[]) = '{}'::int[] AND mp.out_k1 IS NOT NULL
WHERE f.deleted_at IS NULL
GROUP BY 1,2,3;

SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE res_off2 ON COMMIT DROP AS
SELECT date_trunc('month', f.ts::timestamp) AS mo, mp.out_k1, mp.out_k2,
       count((elem->>'val')::float8)::bigint AS cnt,
       round(sum((elem->>'val')::float8)::numeric, 4) AS s
FROM facts_ucol f
JOIN ents_ucol e ON e.id = f.entity_id
CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') AS elem
JOIN maps_ucol mp ON mp.ent_kind = e.kind AND mp.k1 = elem->>'k1' AND mp.k2 = elem->>'k2'
                 AND COALESCE(mp.sub_ids, '{}'::int[]) = '{}'::int[] AND mp.out_k1 IS NOT NULL
WHERE f.deleted_at IS NULL
GROUP BY 1,2,3;

DO $$
DECLARE d int;
BEGIN
    SELECT count(*) INTO d FROM ((TABLE res_on2 EXCEPT ALL TABLE res_off2) UNION ALL (TABLE res_off2 EXCEPT ALL TABLE res_on2)) x;
    IF d <> 0 THEN RAISE EXCEPTION 'post-refresh parity mismatch: % rows', d; END IF;
END $$;
COMMIT;

SELECT count(*) > 0 AS refreshed_ok
FROM (
    SELECT mp.out_k1
    FROM facts_ucol f
    JOIN ents_ucol e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') AS elem
    JOIN maps_ucol mp ON mp.ent_kind = e.kind AND mp.k1 = elem->>'k1' AND mp.k2 = elem->>'k2'
                     AND COALESCE(mp.sub_ids, '{}'::int[]) = '{}'::int[] AND mp.out_k1 = 'ok1_9'
    WHERE f.deleted_at IS NULL
) q;

DROP TABLE facts_ucol CASCADE;
DROP TABLE maps_ucol CASCADE;
DROP TABLE ents_ucol CASCADE;
DROP EXTENSION pg_walinspect;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
