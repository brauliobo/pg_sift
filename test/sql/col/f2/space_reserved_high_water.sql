\set ON_ERROR_STOP on
\pset pager off

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET sift.progress_notices = off;

-- Verify that sift.space() and sift.col_space() account for reserved
-- high_water blocks that lie past physical EOF without reporting
-- used_blocks > relation_blocks, both after CREATE INDEX and after maintain.

CREATE TABLE mem1 (
    entity_id int NOT NULL,
    scope_id int NOT NULL,
    PRIMARY KEY (entity_id, scope_id)
) WITH (autovacuum_enabled = false);

CREATE TABLE facts (
    id bigserial PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO mem1 SELECT g, (g % 5) + 1 FROM generate_series(1, 20) g;
INSERT INTO facts (entity_id, ts, doc)
SELECT (g % 20) + 1,
       DATE '2025-01-01' + (g % 60),
       jsonb_build_object('m', jsonb_build_object('k1', ((g % 10) + 1)::float8))
FROM generate_series(1, 5000) g;
VACUUM FREEZE facts, mem1;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
    WITH (key_order = 'entity_id, ts', paths = 'doc.m.* float8');
CREATE INDEX preagg_day ON facts USING sift_preagg (entity_id, ts)
    WITH (base = facts_col, unnest = 'doc.m.*', measures = 'avg(value), count(distinct id)', granularity = granule)
    WHERE deleted_at IS NULL;
CREATE INDEX scope_a ON facts USING sift_scope (entity_id, ts)
    WITH (base = facts_col, pairs = 'mem1(entity_id, scope_id)', measures = 'doc.m.*: [6.0, 8.0]')
    WHERE deleted_at IS NULL;
CREATE INDEX proj_a ON facts USING sift_proj (ts, entity_id)
    WITH (base = facts_col);

SELECT idx,
       s.used_blocks <= s.relation_blocks AS used_ok,
       s.free_blocks >= 0 AS free_ok
FROM unnest(ARRAY['facts_col', 'preagg_day', 'scope_a', 'proj_a']) AS idx
CROSS JOIN LATERAL sift.space(idx::regclass) AS s
ORDER BY idx;

SELECT s.used_blocks = c.used_blocks AS used_match,
       s.free_blocks = c.reusable_blocks + c.pending_blocks AS free_match,
       s.relation_blocks = c.relation_blocks AS rel_match,
       s.high_water = c.high_water AS hw_match
FROM sift.space('facts_col'::regclass) AS s
CROSS JOIN sift.col_space('facts_col'::regclass) AS c;

SELECT sift.maintain('facts_col'::regclass) IS NOT NULL AS maintained_col;
SELECT sift.maintain('preagg_day'::regclass) IS NOT NULL AS maintained_preagg;
SELECT sift.maintain('scope_a'::regclass) IS NOT NULL AS maintained_scope;
SELECT sift.maintain('proj_a'::regclass) IS NOT NULL AS maintained_proj;

SELECT idx,
       s.used_blocks <= s.relation_blocks AS used_ok,
       s.free_blocks >= 0 AS free_ok
FROM unnest(ARRAY['facts_col', 'preagg_day', 'scope_a', 'proj_a']) AS idx
CROSS JOIN LATERAL sift.space(idx::regclass) AS s
ORDER BY idx;

SELECT s.used_blocks = c.used_blocks AS used_match,
       s.free_blocks = c.reusable_blocks + c.pending_blocks AS free_match,
       s.relation_blocks = c.relation_blocks AS rel_match,
       s.high_water = c.high_water AS hw_match
FROM sift.space('facts_col'::regclass) AS s
CROSS JOIN sift.col_space('facts_col'::regclass) AS c;

DROP TABLE facts, mem1;
DROP EXTENSION pg_sift;
