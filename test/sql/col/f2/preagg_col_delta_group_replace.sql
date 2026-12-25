-- preagg_col_delta_group_replace: col_delta group_replace patches stamp only
-- att_first of the shredded JSONB attribute. A sift_preagg reading a later
-- shredded path of the same column must still observe the patch in live reads,
-- sift.status(), and sift.maintain().

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET sift.progress_notices = off;

CREATE TABLE facts (
    id bigserial PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (entity_id, ts, doc)
SELECT ((g - 1) % 20) + 1,
       DATE '2025-01-01' + ((g - 1) % 60),
       jsonb_build_object(
           'm', jsonb_build_object('k1', ((g % 10) + 1)::float8),
           'items', jsonb_build_array(
               jsonb_build_object('k1', 'a1', 'k2', 'b1', 'tag', 'p', 'val', 1.0)
           )
       )
FROM generate_series(1, 10000) g;
VACUUM FREEZE facts;

-- doc.mapped precedes doc.m.* in paths, so att_first of doc is doc.mapped.
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
    WITH (
        key_order = 'entity_id, ts',
        paths = 'doc.mapped astext, doc.m.* float8, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
        preagg = 'basic'
    );

CREATE INDEX preagg_map ON facts USING sift_preagg (entity_id, ts)
    WITH (base = facts_col, unnest = 'doc.m.*', measures = 'avg(value), count(distinct id)', granularity = granule)
    WHERE deleted_at IS NULL;

UPDATE facts SET doc = jsonb_set(doc, '{m,k1}', '9.0'::jsonb) WHERE id % 2 = 0;

SELECT relation, dirty_granules > 0 AS has_dirty_granules
FROM sift.status()
WHERE relation::text = 'preagg_map';

-- Parity BEFORE sift.maintain('preagg_map')
BEGIN ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE pre_on ON COMMIT DROP AS
SELECT kv.key, count(*)::bigint AS n, round(avg(kv.value::float8)::numeric, 6) AS avg_v
FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.doc->'m') kv
WHERE f.deleted_at IS NULL AND f.entity_id <= 10
GROUP BY 1 ORDER BY 1;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE pre_off ON COMMIT DROP AS
SELECT kv.key, count(*)::bigint AS n, round(avg(kv.value::float8)::numeric, 6) AS avg_v
FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.doc->'m') kv
WHERE f.deleted_at IS NULL AND f.entity_id <= 10
GROUP BY 1 ORDER BY 1;

SELECT 'PRE_MATCH' AS check_name, count(*) = 0 AS ok
FROM (
    (TABLE pre_on EXCEPT ALL TABLE pre_off)
    UNION ALL
    (TABLE pre_off EXCEPT ALL TABLE pre_on)
) x;
COMMIT;

SELECT count(*) >= 0 AS maintained FROM sift.maintain('preagg_map');

-- Parity AFTER sift.maintain('preagg_map')
BEGIN ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE post_on ON COMMIT DROP AS
SELECT kv.key, count(*)::bigint AS n, round(avg(kv.value::float8)::numeric, 6) AS avg_v
FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.doc->'m') kv
WHERE f.deleted_at IS NULL AND f.entity_id <= 10
GROUP BY 1 ORDER BY 1;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE post_off ON COMMIT DROP AS
SELECT kv.key, count(*)::bigint AS n, round(avg(kv.value::float8)::numeric, 6) AS avg_v
FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.doc->'m') kv
WHERE f.deleted_at IS NULL AND f.entity_id <= 10
GROUP BY 1 ORDER BY 1;

SELECT 'POST_MATCH' AS check_name, count(*) = 0 AS ok
FROM (
    (TABLE post_on EXCEPT ALL TABLE post_off)
    UNION ALL
    (TABLE post_off EXCEPT ALL TABLE post_on)
) x;
COMMIT;

DROP TABLE facts;
DROP EXTENSION pg_sift;
