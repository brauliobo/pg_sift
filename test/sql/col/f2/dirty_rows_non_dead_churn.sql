\set ON_ERROR_STOP on
\pset pager off

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET sift.progress_notices = off;

-- Verify that sift.status().dirty_rows counts affected rows (and sift.health()
-- reports derived_lag = 'warn') for col_delta updates, lookup-table (maps)
-- changes, and membership (mem1) changes even when last_maint_at is recent.

CREATE TABLE ents (
    id int PRIMARY KEY,
    kind text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE maps (
    id serial PRIMARY KEY,
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text,
    scopes int[]
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX maps_uniq ON maps (COALESCE(scopes, '{}'::int[]), kind, k1, k2);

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

INSERT INTO ents SELECT g, CASE WHEN g <= 10 THEN 'kindA' ELSE 'kindB' END FROM generate_series(1, 20) g;
INSERT INTO maps (kind, k1, k2, out_k1, out_k2, scopes) VALUES
    ('kindA', 'a1', 'b1', 'OK1_A', 'O1', '{}'),
    ('kindA', 'a2', 'b2', 'OK1_B', 'O2', '{}'),
    ('kindB', 'a1', 'b1', 'OK1_C', 'O3', '{}'),
    ('kindB', 'a2', 'b2', 'OK1_D', 'O4', '{}');
INSERT INTO mem1 SELECT g, CASE WHEN g <= 10 THEN 100 ELSE 200 END FROM generate_series(1, 20) g;

INSERT INTO facts (entity_id, ts, doc)
SELECT ((g - 1) % 20) + 1,
       DATE '2025-01-01' + ((g - 1) % 60),
       jsonb_build_object(
           'm', jsonb_build_object('k1', ((g % 10) + 1)::float8),
           'items', jsonb_build_array(
               jsonb_build_object('k1', CASE WHEN g % 2 = 0 THEN 'a1' ELSE 'a2' END,
                                  'k2', CASE WHEN g % 2 = 0 THEN 'b1' ELSE 'b2' END,
                                  'tag', 'p',
                                  'val', ((g % 10) + 1)::float8)
           )
       )
FROM generate_series(1, 10000) g;
VACUUM FREEZE ents, maps, mem1, facts;

CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = 'id');
CREATE INDEX maps_jrnl ON maps USING sift_col (id) WITH (track_changes = 'id');

CREATE INDEX facts_m_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
    WITH (key_order = 'entity_id, ts', paths = 'doc.m.* float8');
CREATE INDEX facts_l_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
    WITH (key_order = 'entity_id, ts',
          paths = 'doc.mapped astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
          preagg = 'basic');

CREATE INDEX preagg_map ON facts USING sift_preagg (entity_id, ts)
    WITH (base = facts_m_col, unnest = 'doc.m.*', measures = 'avg(value), count(distinct id)', granularity = granule)
    WHERE deleted_at IS NULL;

CREATE INDEX preagg_list ON facts USING sift_preagg (entity_id, ts)
    WITH (base = facts_l_col, unnest = 'doc.items', dims = 'out_k1, out_k2',
          measures = 'avg(val), count(val), per_fact', element_enum = tag,
          list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scopes, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
          granularity = granule)
    WHERE deleted_at IS NULL;

CREATE INDEX scope_a ON facts USING sift_scope (entity_id, ts)
    WITH (base = facts_m_col, pairs = 'mem1(entity_id, scope_id)', measures = 'doc.m.*: [6.0, 8.0]')
    WHERE deleted_at IS NULL;

-- Establish recent last_maint_at on all three derived indexes.
UPDATE maps SET out_k1 = out_k1 || '_0' WHERE id = 1;
UPDATE mem1 SET scope_id = 200 WHERE entity_id = 1;
UPDATE facts SET doc = jsonb_set(doc, '{m,k1}', '2.0'::jsonb) WHERE id = 1;
SELECT * FROM sift.maintain('facts_m_col');
SELECT * FROM sift.maintain('facts_l_col');
SELECT * FROM sift.maintain('preagg_map');
SELECT * FROM sift.maintain('preagg_list');
SELECT * FROM sift.maintain('scope_a');

-- 1) lookup churn (preagg_list), 2) pairs churn (scope_a),
-- 3) col_delta churn on doc.m.k1 (preagg_map and scope_a).
UPDATE maps SET out_k1 = out_k1 || '_NEW';
UPDATE mem1 SET scope_id = CASE WHEN scope_id = 100 THEN 200 ELSE 100 END;
UPDATE facts SET doc = jsonb_set(doc, '{m,k1}', '9.0'::jsonb) WHERE id % 2 = 0;

SELECT s.relation,
       s.am,
       s.live_rows,
       s.dirty_rows > 0 AS has_dirty_rows,
       s.dirty_granules > 0 AS has_dirty_granules,
       h.severity,
       h.check_name
FROM sift.status() s
LEFT JOIN sift.health() h ON h.relation = s.relation AND h.check_name = 'derived_lag'
WHERE s.relation::text IN ('preagg_map', 'preagg_list', 'scope_a')
ORDER BY s.relation::text;

DROP TABLE facts, mem1, maps, ents;
DROP EXTENSION pg_sift;
