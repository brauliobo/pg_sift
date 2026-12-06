\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';
DO $$ BEGIN
    IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
        PERFORM set_config('sift.test_create_format1', 'off', false);
    END IF;
END $$;

CREATE TABLE entities (
    id int PRIMARY KEY,
    loc text,
    code text
) WITH (autovacuum_enabled = false);

CREATE TABLE entity_clusters (
    entity_id int NOT NULL,
    cluster_id int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX entity_clusters_active_pairs
    ON entity_clusters (entity_id, cluster_id) WHERE deleted_at IS NULL;

CREATE TABLE key_maps (
    source_id int NOT NULL,
    src_key text NOT NULL,
    mapped_cat text,
    mapped_sub text
) WITH (autovacuum_enabled = false);

CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    source_id int NOT NULL,
    event_date date NOT NULL,
    deleted_at timestamptz,
    scores jsonb
) WITH (autovacuum_enabled = false);

-- Sparse max id (341500) reproduces dense-table budget starvation at standard work_mem = 4MB.
INSERT INTO entities
SELECT CASE WHEN g = 20 THEN 341500 ELSE g END,
       'loc_' || (g % 5),
       'C' || (g % 3)
FROM generate_series(1, 20) g;

INSERT INTO entity_clusters
SELECT id, 1, NULL FROM entities;

-- 137 lookup rows; three keys share ('overall', 'all') to exercise multipass COUNT(DISTINCT id),
-- and 'alt_key' maps to 'other_cat' to exercise expand_on() interleaving on LEFT JOIN ... ON.
INSERT INTO key_maps
SELECT 1 + (g % 3), 'key_' || g, 'cat_' || (g % 4), 'sub_' || (g % 5)
FROM generate_series(1, 132) g;
INSERT INTO key_maps VALUES
    (1, 'total', 'overall', 'all'),
    (1, 'total_a1', 'overall', 'all'),
    (1, 'total_a2', 'overall', 'all'),
    (1, 'total_sub1', 'overall', 'sub1'),
    (1, 'alt_key', 'other_cat', 'other_sub');

INSERT INTO facts
SELECT g,
       CASE WHEN g % 20 = 0 THEN 341500 ELSE 1 + (g % 19) END,
       1,
       DATE '2025-01-01' + (g % 60),
       NULL,
       jsonb_build_object(
           'total', (5 + (g % 5))::float8,
           'total_a1', (6 + (g % 4))::float8,
           'total_a2', (7 + (g % 3))::float8,
           'total_sub1', (4 + (g % 6))::float8,
           'alt_key', (7 + (g % 3))::float8
       )
FROM generate_series(1, 200) g;

CREATE INDEX facts_sift_col ON facts
USING sift_col (id, entity_id, source_id, event_date, deleted_at, scores)
WITH (
    key_order = 'entity_id, event_date',
    paths = 'scores.* float8',
    buckets = 'scores.*: [6.0, 8.0]',
    scope = 'cluster_id: entity_id -> entity_clusters(entity_id, cluster_id) using entity_clusters_active_pairs'
);

VACUUM (FREEZE, ANALYZE) entities;
VACUUM (FREEZE, ANALYZE) entity_clusters;
VACUUM (FREEZE, ANALYZE) key_maps;
VACUUM (FREEZE, ANALYZE) facts;

CREATE FUNCTION pg_temp.check_case(q text)
RETURNS TABLE (matching boolean, uses_sift boolean, single_pass boolean)
LANGUAGE plpgsql AS $$
DECLARE want text; got text; plan text := ''; l text; passes int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    want := sift_helpers.sorted_rows(q);
    SET LOCAL sift.enable_agg = on;
    FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, SUMMARY OFF, TIMING OFF) ' || q LOOP
        plan := plan || l || E'\n';
    END LOOP;
    got := sift_helpers.sorted_rows(q);
    passes := coalesce(((regexp_match(plan, 'Lookup Passes: ([0-9]+)'))[1])::int, 1);
    RETURN QUERY SELECT
        got IS NOT DISTINCT FROM want AND want IS NOT NULL AND want <> '',
        plan ~ 'Custom Scan \(Sift Aggregate\)',
        passes = 1;
END $$;

-- 1. B1: sparse entities + scope + jsonb_each + LEFT JOIN key_maps at work_mem = 4MB stays single-pass.
SET work_mem = '4MB';
SELECT 'b1_sparse_star_4mb' AS case_name, * FROM pg_temp.check_case($q$
    SELECT coalesce(km.mapped_cat, split_part(r.key, '_', 1)) AS cat,
           coalesce(km.mapped_sub, nullif(split_part(r.key, '_', 2), '')) AS sub,
           date_trunc('month', f.event_date)::date AS dt,
           jsonb_build_object('loc', e.loc) AS dim,
           round(avg((r.value #>> '{}')::float)::numeric, 6) AS avg_val,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.entity_id) AS cnt_ent,
           count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float >= 8.0) AS hi_cnt
    FROM facts f
    JOIN entities e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_each(f.scores) AS r(key, value)
    LEFT JOIN key_maps km ON km.source_id = f.source_id AND km.src_key = r.key
    WHERE f.deleted_at IS NULL
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
    GROUP BY 1, 2, 3, 4
$q$);

-- 2. B3 (expand_on guard): LEFT JOIN with non-key ON condition interleaves matched and unmatched pairs.
SELECT 'b3_expand_on_left_join' AS case_name, * FROM pg_temp.check_case($q$
    SELECT coalesce(km.mapped_cat, 'overall') AS cat,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.entity_id) AS cnt_ent
    FROM facts f
    JOIN entities e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_each(f.scores) AS r(key, value)
    LEFT JOIN key_maps km ON km.source_id = f.source_id AND km.src_key = r.key AND km.mapped_cat = 'overall'
    WHERE f.deleted_at IS NULL
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
    GROUP BY 1
$q$);

-- 3. B2 + B3 under forced multipass: pad key_maps > 64kB budget so multipass runs with empty partitions.
INSERT INTO key_maps
SELECT 2 + (g % 5), 'pad_key_' || g, 'pad_' || repeat('x', 240) || '_' || g, 'sub_' || g
FROM generate_series(1, 350) g;
ANALYZE key_maps;
SET work_mem = '64kB';
SELECT 'b2_b3_genuine_multipass' AS case_name, matching, uses_sift, NOT single_pass AS multipass
FROM pg_temp.check_case($q$
    SELECT coalesce(km.mapped_cat, split_part(r.key, '_', 1)) AS cat,
           coalesce(km.mapped_sub, nullif(split_part(r.key, '_', 2), '')) AS sub,
           e.loc,
           round(avg((r.value #>> '{}')::float)::numeric, 6) AS avg_val,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.entity_id) AS cnt_ent,
           count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float >= 8.0) AS hi_cnt
    FROM facts f
    JOIN entities e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_each(f.scores) AS r(key, value)
    LEFT JOIN key_maps km ON km.source_id = f.source_id AND km.src_key = r.key
    WHERE f.deleted_at IS NULL
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
    GROUP BY 1, 2, 3
$q$);

-- 4. 2-table RELOPT_JOINREL dim (entity_clusters JOIN entities with sparse e.id span) beside 150-row LEFT JOIN key_maps at work_mem = 4MB stays single-pass.
DELETE FROM key_maps WHERE src_key LIKE 'pad_key_%';
INSERT INTO key_maps
SELECT 2 + (g % 2), 'extra_key_' || g, 'cat_' || (g % 4), 'sub_' || (g % 5)
FROM generate_series(1, 13) g;
INSERT INTO entities
SELECT g, 'loc_' || (g % 5), repeat('C', 100) || (g % 3)
FROM generate_series(21, 2000) g;
INSERT INTO entity_clusters
SELECT id, 2, NULL FROM entities WHERE id <= 8 OR id = 341500;
CREATE INDEX entity_clusters_cluster
    ON entity_clusters (cluster_id, entity_id) WHERE deleted_at IS NULL;
INSERT INTO facts
SELECT g,
       CASE WHEN g % 20 = 0 THEN 341500 ELSE 1 + (g % 19) END,
       1,
       DATE '2025-01-01' + (g % 60),
       NULL,
       jsonb_build_object(
           'total', (5 + (g % 5))::float8,
           'total_a1', (6 + (g % 4))::float8,
           'total_a2', (7 + (g % 3))::float8,
           'total_sub1', (4 + (g % 6))::float8,
           'alt_key', (7 + (g % 3))::float8
       )
FROM generate_series(201, 2000) g;
VACUUM (FREEZE, ANALYZE) entities;
VACUUM (FREEZE, ANALYZE) entity_clusters;
VACUUM (FREEZE, ANALYZE) key_maps;
VACUUM (FREEZE, ANALYZE) facts;
SET work_mem = '4MB';
SELECT 'joinrel_sparse_4mb' AS case_name, * FROM pg_temp.check_case($q$
    SELECT coalesce(km.mapped_cat, split_part(r.key, '_', 1)) AS cat,
           coalesce(km.mapped_sub, nullif(split_part(r.key, '_', 2), '')) AS sub,
           date_trunc('month', f.event_date)::date AS dt,
           jsonb_build_object('loc', e.loc) AS dim,
           round(avg((r.value #>> '{}')::float)::numeric, 6) AS avg_val,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.entity_id) AS cnt_ent,
           count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float >= 8.0) AS hi_cnt
    FROM facts f
    JOIN entities e ON e.id = f.entity_id
    JOIN entity_clusters ec ON ec.entity_id = e.id AND ec.deleted_at IS NULL AND ec.cluster_id = 2
    CROSS JOIN LATERAL jsonb_each(f.scores) AS r(key, value)
    LEFT JOIN key_maps km ON km.source_id = f.source_id AND km.src_key = r.key
    WHERE f.deleted_at IS NULL
    GROUP BY 1, 2, 3, 4
$q$);

DROP TABLE facts, key_maps, entity_clusters, entities;
DROP EXTENSION pg_sift_helpers, pg_sift;
