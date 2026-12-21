-- ALTER TABLE ... SET ACCESS METHOD heap drops derived sift_scope indexes
-- internally via sift_drop_object(), bypassing sql_drop event triggers.
-- The auto-created *_sift_journal index and its sift_track_* triggers on the
-- pairs table must be cleaned up once the last scope index using it is dropped.
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET sift.progress_notices = off;

CREATE TABLE mem1 (
    entity_id int NOT NULL,
    scope_id int NOT NULL,
    PRIMARY KEY (entity_id, scope_id)
) WITH (autovacuum_enabled = false);
INSERT INTO mem1 SELECT g, 100 + (g % 2) FROM generate_series(1, 10) g;

CREATE TABLE facts_st (
    id bigint NOT NULL,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);

SELECT sift.table_set_paths('facts_st', 'doc', 'doc.m.* float8');
SELECT sift.table_set_option('facts_st', 'key_order', 'entity_id, ts');

INSERT INTO facts_st
SELECT g, ((g - 1) % 10) + 1, DATE '2025-01-01' + ((g - 1) % 20), NULL,
       jsonb_build_object('m', jsonb_build_object('k1', ((g % 10) + 1)::float8))
FROM generate_series(1, 100) g;

CREATE INDEX scope_a ON facts_st USING sift_scope (entity_id, ts)
    WITH (pairs = 'mem1(entity_id, scope_id)', measures = 'doc.m.*: [6.0, 8.0]')
    WHERE deleted_at IS NULL;

SELECT count(*) AS journals_before
FROM pg_indexes
WHERE tablename = 'mem1' AND indexname LIKE '%_sift_journal';

SELECT count(*) AS triggers_before
FROM pg_trigger
WHERE tgrelid = 'mem1'::regclass AND tgname LIKE 'sift_track_%';

ALTER TABLE facts_st SET ACCESS METHOD heap;

SELECT indexname, tablename
FROM pg_indexes
WHERE tablename IN ('facts_st', 'mem1')
ORDER BY tablename, indexname;

SELECT count(*) AS triggers_after
FROM pg_trigger
WHERE tgrelid = 'mem1'::regclass AND tgname LIKE 'sift_track_%';

DROP TABLE facts_st, mem1;
