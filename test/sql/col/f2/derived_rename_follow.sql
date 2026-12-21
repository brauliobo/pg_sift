\set ON_ERROR_STOP on
\pset pager off

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET sift.progress_notices = off;

CREATE SCHEMA s1;
CREATE SCHEMA s2;

CREATE TABLE s1.ents (
    id int PRIMARY KEY,
    kind text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE s1.maps (
    id serial PRIMARY KEY,
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text,
    scopes int[]
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX maps_uniq ON s1.maps (COALESCE(scopes, '{}'::int[]), kind, k1, k2);

CREATE TABLE s1.mem1 (
    entity_id int NOT NULL,
    scope_id int NOT NULL,
    PRIMARY KEY (entity_id, scope_id)
) WITH (autovacuum_enabled = false);

CREATE TABLE s1.facts (
    id bigserial PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO s1.ents SELECT g, CASE WHEN g <= 5 THEN 'kA' ELSE 'kB' END FROM generate_series(1, 10) g;
INSERT INTO s1.maps (kind, k1, k2, out_k1, out_k2, scopes) VALUES
    ('kA', 'a1', 'b1', 'OK1', 'O1', '{}'),
    ('kB', 'a1', 'b1', 'OK2', 'O2', '{}');
INSERT INTO s1.mem1 SELECT g, 100 + (g % 2) FROM generate_series(1, 10) g;
INSERT INTO s1.facts (entity_id, ts, doc)
SELECT ((g - 1) % 10) + 1,
       DATE '2025-01-01' + ((g - 1) % 30),
       jsonb_build_object(
           'm', jsonb_build_object('k1', ((g % 10) + 1)::float8),
           'items', jsonb_build_array(
               jsonb_build_object('k1', 'a1', 'k2', 'b1', 'tag', 'p', 'val', ((g % 10) + 1)::float8)
           )
       )
FROM generate_series(1, 200) g;

CREATE INDEX ents_col ON s1.ents USING sift_col (id, kind) WITH (track_changes = 'id');
CREATE INDEX maps_jrnl ON s1.maps USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX facts_col ON s1.facts USING sift_col (id, entity_id, ts, deleted_at, doc)
    WITH (key_order = 'entity_id, ts',
          paths = 'doc.m.* float8, doc.items[]{k1 astext, k2 astext, tag astext, val float8}');

CREATE INDEX preagg_list ON s1.facts USING sift_preagg (entity_id, ts)
    WITH (base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2',
          measures = 'avg(val), count(val), per_fact', element_enum = tag,
          list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scopes, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL',
          granularity = granule)
    WHERE deleted_at IS NULL;

CREATE INDEX scope_a ON s1.facts USING sift_scope (entity_id, ts)
    WITH (base = facts_col, pairs = 'mem1(entity_id, scope_id)', measures = 'doc.m.*: [6.0, 8.0]')
    WHERE deleted_at IS NULL;

CREATE INDEX proj_a ON s1.facts USING sift_proj (entity_id, ts)
    WITH (base = facts_col)
    WHERE deleted_at IS NULL;

-- Case 1: Move facts to schema s2 while ents/maps/mem1 remain in s1.
ALTER TABLE s1.facts SET SCHEMA s2;

SELECT relation, state
FROM sift.status()
WHERE table_name = 's2.facts'::regclass
ORDER BY relation::text;

SELECT count(*) AS maintain_ok FROM (
    SELECT * FROM sift.maintain('s2.preagg_list')
    UNION ALL
    SELECT * FROM sift.maintain('s2.scope_a')
) t;

-- Case 2: Rename referenced lookup and pairs tables.
ALTER TABLE s2.facts SET SCHEMA s1;
ALTER TABLE s1.mem1 RENAME TO mem1_v2;
ALTER TABLE s1.ents RENAME TO ents_v2;
ALTER TABLE s1.maps RENAME TO maps_v2;

SELECT relation, state
FROM sift.status()
WHERE table_name = 's1.facts'::regclass
ORDER BY relation::text;

SELECT count(*) AS maintain_ok FROM (
    SELECT * FROM sift.maintain('s1.preagg_list')
    UNION ALL
    SELECT * FROM sift.maintain('s1.scope_a')
) t;

-- Case 3: Rename jsonb column doc on facts and referenced column on mem1_v2.
ALTER TABLE s1.facts RENAME COLUMN doc TO doc_v2;
ALTER TABLE s1.mem1_v2 RENAME COLUMN scope_id TO scope_id_v2;

SELECT relation, state
FROM sift.status()
WHERE table_name = 's1.facts'::regclass
ORDER BY relation::text;

SELECT count(*) AS maintain_ok FROM (
    SELECT * FROM sift.maintain('s1.preagg_list')
    UNION ALL
    SELECT * FROM sift.maintain('s1.scope_a')
    UNION ALL
    SELECT * FROM sift.maintain('s1.proj_a')
) t;

SELECT count(*) AS check_bad FROM (
    SELECT * FROM sift.check('s1.preagg_list')
    UNION ALL
    SELECT * FROM sift.check('s1.scope_a')
    UNION ALL
    SELECT * FROM sift.check('s1.proj_a')
) t;

-- Heap parity check after all three DDL forms.
SELECT count(*) AS row_count, round(avg((doc_v2->'m'->>'k1')::float8)::numeric, 4) AS avg_k1
FROM s1.facts
WHERE deleted_at IS NULL;

-- Health check surfaces failing derived indexes even when maint_failures = 0.
SELECT relation, severity, check_name
FROM sift_internal.health_over(
    jsonb_build_array(jsonb_build_object(
        'relation', 's1.scope_a'::regclass::oid,
        'table_name', 's1.facts'::regclass::oid,
        'am', 'sift_scope',
        'state', 'failing',
        'format_major', 2,
        'format_note', 'Format 2.0 derived index (unreadable ledger: 42P01: missing relation)',
        'size_bytes', 8192,
        'quarantined', false,
        'maint_failures', 0,
        'free_bytes', 0,
        'dead_pct', 0,
        'dead_rows', 0,
        'dirty_rows', 0,
        'live_rows', 0
    ))
)
WHERE check_name = 'derived_failing';

DROP SCHEMA s2 CASCADE;
DROP SCHEMA s1 CASCADE;
DROP EXTENSION pg_sift;
