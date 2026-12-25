\set ON_ERROR_STOP on
\pset pager off

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET sift.progress_notices = off;

-- Partitioned derived indexes must record a pg_depend edge to their
-- partitioned base index, keep base= in sync on rename, refuse DROP without
-- CASCADE, and reject ATTACH PARTITION when derived definitions differ.

CREATE TABLE facts (
    id bigint NOT NULL,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
) PARTITION BY RANGE (ts);

CREATE TABLE facts_p1 PARTITION OF facts
    FOR VALUES FROM ('2025-01-01') TO ('2025-02-01')
    WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT g, ((g - 1) % 10) + 1, DATE '2025-01-01' + ((g - 1) % 28), NULL,
       jsonb_build_object('m', jsonb_build_object('k1', ((g % 10) + 1)::float8))
FROM generate_series(1, 100) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
    WITH (key_order = 'entity_id, ts', paths = 'doc.m.* float8');
CREATE INDEX preagg_day ON facts USING sift_preagg (entity_id, ts)
    WITH (base = facts_col, unnest = 'doc.m.*', measures = 'avg(value), count(distinct id)', granularity = granule)
    WHERE deleted_at IS NULL;
CREATE INDEX proj_a ON facts USING sift_proj (ts, entity_id)
    INCLUDE (id) WITH (base = facts_col)
    WHERE deleted_at IS NULL;

-- 1. Renaming the partitioned base updates base= on parent derived indexes.
ALTER INDEX facts_col RENAME TO facts_col_v2;

SELECT relname, relkind, reloptions
FROM pg_class
WHERE relname IN ('facts_col_v2', 'preagg_day', 'proj_a')
ORDER BY relname;

CREATE TABLE facts_p2 PARTITION OF facts
    FOR VALUES FROM ('2025-02-01') TO ('2025-03-01')
    WITH (autovacuum_enabled = false);

-- 2. Dropping the partitioned base on an empty partitioned table without
-- CASCADE is rejected by pg_depend.
CREATE TABLE facts_empty (
    id bigint NOT NULL,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
) PARTITION BY RANGE (ts);
CREATE INDEX fe_col ON facts_empty USING sift_col (id, entity_id, ts, deleted_at, doc)
    WITH (paths = 'doc.m.* float8');
CREATE INDEX fe_preagg ON facts_empty USING sift_preagg (entity_id, ts)
    WITH (base = fe_col, unnest = 'doc.m.*', measures = 'avg(value)')
    WHERE deleted_at IS NULL;

DO $$
BEGIN
    DROP INDEX fe_col;
    RAISE EXCEPTION 'DROP INDEX fe_col succeeded without CASCADE';
EXCEPTION WHEN dependent_objects_still_exist THEN
    NULL;
END $$;

-- 3. ATTACH PARTITION rejects a child derived index with mismatched options.
CREATE TABLE facts_p3 (
    id bigint NOT NULL,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);
CREATE INDEX facts_p3_col ON facts_p3 USING sift_col (id, entity_id, ts, deleted_at, doc)
    WITH (key_order = 'entity_id, ts', paths = 'doc.m.* float8, doc.other.* float8');
CREATE INDEX facts_p3_preagg ON facts_p3 USING sift_preagg (entity_id, ts)
    WITH (base = facts_p3_col, unnest = 'doc.other.*', measures = 'sum(value)', granularity = part)
    WHERE deleted_at IS NULL;

DO $$
BEGIN
    ALTER TABLE facts ATTACH PARTITION facts_p3 FOR VALUES FROM ('2025-03-01') TO ('2025-04-01');
    RAISE EXCEPTION 'ATTACH PARTITION accepted mismatched derived index';
EXCEPTION WHEN invalid_object_definition THEN
    NULL;
END $$;

DROP TABLE facts_p3, facts_empty, facts;
DROP EXTENSION pg_sift;
