SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET sift.progress_notices = off;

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

INSERT INTO mem1 SELECT g, (g % 5) + 1 FROM generate_series(1, 50) g;
INSERT INTO facts (entity_id, ts, doc)
SELECT ((g - 1) % 50) + 1,
       DATE '2025-01-01' + ((g - 1) % 180),
       jsonb_build_object('m', jsonb_build_object('k1', ((g % 10) + 1)::float8))
FROM generate_series(1, 15000) g;
VACUUM FREEZE mem1, facts;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
    WITH (key_order = 'entity_id, ts', paths = 'doc.m.* float8');
CREATE INDEX scope_a ON facts USING sift_scope (entity_id, ts)
    WITH (base = facts_col, pairs = 'mem1(entity_id, scope_id)', measures = 'doc.m.*: [6.0, 8.0]')
    WHERE deleted_at IS NULL;

-- Churn pairs and facts so compaction emits a bridge entry for scope_a.
UPDATE mem1 SET scope_id = (scope_id % 5) + 1 WHERE entity_id <= 20;
UPDATE facts SET doc = jsonb_set(doc, '{m,k1}', '9.0'::jsonb) WHERE id % 5 = 0;
DELETE FROM facts WHERE id % 7 = 0;
INSERT INTO facts (entity_id, ts, doc)
SELECT ((g - 1) % 50) + 1,
       DATE '2025-01-01' + ((g - 1) % 180),
       jsonb_build_object('m', jsonb_build_object('k1', ((g % 10) + 1)::float8))
FROM generate_series(1, 4000) g;

SELECT status FROM sift.maintain('facts_col');
SELECT status FROM sift.maintain('scope_a');

-- Right after maintain returns done, scope_a must not report lag from its own bridge prune.
SELECT relation, state, live_rows, dirty_rows, dirty_granules
FROM sift.status('scope_a');

SELECT relation, severity, check_name, detail
FROM sift.health()
WHERE relation = 'scope_a'::regclass AND check_name = 'derived_lag';

-- A second maintain with no new DML must return done and write nothing.
-- Measure backend-local WAL via EXPLAIN (ANALYZE, WAL) instead of cluster-wide
-- pg_current_wal_lsn() so background Standby/RUNNING_XACTS records from bgwriter
-- cannot advance the LSN during the call.
DO $$
DECLARE
    plan jsonb;
    wal_records bigint;
    wal_fpi bigint;
    wal_bytes bigint;
BEGIN
    EXECUTE $q$EXPLAIN (ANALYZE, WAL, FORMAT JSON) SELECT status FROM sift.maintain('scope_a') WHERE status = 'done'$q$
        INTO plan;
    IF (plan->0->'Plan'->>'Actual Rows')::numeric <> 1 THEN
        RAISE EXCEPTION 'expected second maintain to return done, got %', plan;
    END IF;
    wal_records := COALESCE((plan->0->'Plan'->>'WAL Records')::bigint, 0);
    wal_fpi := COALESCE((plan->0->'Plan'->>'WAL FPI')::bigint, 0);
    wal_bytes := COALESCE((plan->0->'Plan'->>'WAL Bytes')::bigint, 0);
    IF wal_records <> 0 OR wal_fpi <> 0 OR wal_bytes <> 0 THEN
        RAISE EXCEPTION 'expected 0 WAL on second maintain, got records=% fpi=% bytes=%',
            wal_records, wal_fpi, wal_bytes;
    END IF;
END $$;

DROP TABLE facts, mem1;
