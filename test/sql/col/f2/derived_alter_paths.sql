CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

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

INSERT INTO mem1 SELECT g, 100 + (g % 2) FROM generate_series(1, 10) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
    WITH (key_order = 'entity_id, ts', paths = 'doc.m.* float8');
CREATE INDEX preagg_day ON facts USING sift_preagg (entity_id, ts)
    WITH (base = facts_col, unnest = 'doc.m.*', measures = 'avg(value), count(distinct id)', granularity = granule)
    WHERE deleted_at IS NULL;
CREATE INDEX scope_a ON facts USING sift_scope (entity_id, ts)
    WITH (base = facts_col, pairs = 'mem1(entity_id, scope_id)', measures = 'doc.m.*: [6.0, 8.0]')
    WHERE deleted_at IS NULL;

-- Removing paths required by attached derived indexes on an empty base must fail.
ALTER INDEX facts_col SET (paths = 'doc.other.* float8');

SELECT relation::regclass::text AS index_name, state
FROM sift.status()
WHERE relation IN ('preagg_day'::regclass, 'scope_a'::regclass)
ORDER BY 1;

INSERT INTO facts (entity_id, ts, doc)
SELECT ((g - 1) % 10) + 1, DATE '2025-01-01' + (g % 10),
       jsonb_build_object('m', jsonb_build_object('k1', 7.0), 'other', jsonb_build_object('k1', 3.0))
FROM generate_series(1, 20) g;
REINDEX INDEX facts_col;
SELECT status FROM sift.maintain('preagg_day');
SELECT relation::regclass::text AS index_name, state
FROM sift.status()
WHERE relation IN ('preagg_day'::regclass, 'scope_a'::regclass)
ORDER BY 1;

DROP TABLE facts;
DROP TABLE mem1;
DROP EXTENSION pg_sift;
