CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\pset format unaligned
\pset tuples_only on

CREATE TABLE facts(entity_id int, event_date int, metrics jsonb, body text);
CREATE TABLE facts_heap (LIKE facts);
CREATE FUNCTION delta_bytes() RETURNS bigint LANGUAGE sql AS $$
 SELECT coalesce(sum(bytes), 0)::bigint FROM sift.index_size_breakdown('facts_idx'::text::regclass) WHERE category = 'col_delta'
$$;
CREATE FUNCTION same_rows() RETURNS boolean LANGUAGE sql AS $$
 SELECT NOT EXISTS ((TABLE facts EXCEPT ALL TABLE facts_heap) UNION ALL (TABLE facts_heap EXCEPT ALL TABLE facts))
$$;
INSERT INTO facts SELECT i, i, '{"v":1}', 'x' FROM generate_series(1, 128) i;
INSERT INTO facts_heap TABLE facts;
CREATE INDEX facts_idx ON facts USING sift_col(entity_id, event_date, metrics, body)
 WITH (key_order='entity_id', paths='metrics.v int4', track_changes='entity_id');
SET work_mem = '64kB';
SET maintenance_work_mem = '1MB';
BEGIN;
INSERT INTO facts SELECT i, i, '{"v":1}', 'x' FROM generate_series(129, 16498) i;
UPDATE facts SET event_date = event_date + 1 WHERE entity_id <= 128;
COMMIT;
INSERT INTO facts_heap SELECT i, i, '{"v":1}', 'x' FROM generate_series(129, 16498) i;
UPDATE facts_heap SET event_date = event_date + 1 WHERE entity_id <= 128;
RESET work_mem;
RESET maintenance_work_mem;
SET enable_seqscan = off;
SELECT 'statement', live_rows, dead_rows, dirty_rows, delta_bytes() > 0, same_rows() FROM sift.status('facts_idx');

TRUNCATE facts, facts_heap;
INSERT INTO facts SELECT i, i, '{"v":1}', 'x' FROM generate_series(1, 100) i;
INSERT INTO facts_heap TABLE facts;
REINDEX INDEX facts_idx;
INSERT INTO facts VALUES (101, 1, '{"v":1}', 'x');
INSERT INTO facts_heap VALUES (101, 1, '{"v":1}', 'x');
SELECT delta_bytes() AS before \gset
UPDATE facts SET event_date = 2 WHERE entity_id = 101;
UPDATE facts_heap SET event_date = 2 WHERE entity_id = 101;
SELECT 'slab', delta_bytes() = :before, l0_parts = 0, same_rows() FROM sift.status('facts_idx');
BEGIN;
SAVEPOINT undo;
UPDATE facts SET event_date = -1;
SELECT count(*) = 101 FROM facts WHERE event_date = -1;
ROLLBACK TO undo;
UPDATE facts SET event_date = 3 WHERE entity_id = 101;
COMMIT;
UPDATE facts_heap SET event_date = 3 WHERE entity_id = 101;
SELECT 'remap', same_rows(), dirty_rows > 0 AND dead_rows = 0 FROM sift.status('facts_idx');

REINDEX INDEX facts_idx;
UPDATE facts SET body = repeat('x', 3810) WHERE entity_id = 1;
UPDATE facts_heap SET body = repeat('x', 3810) WHERE entity_id = 1;
SELECT 'payload', delta_bytes() > 0, same_rows();
UPDATE facts SET body = repeat('x', 3840) WHERE entity_id = 2;
UPDATE facts_heap SET body = repeat('x', 3840) WHERE entity_id = 2;
SELECT 'oversize', dirty_rows > 0, same_rows() FROM sift.status('facts_idx');

REINDEX INDEX facts_idx;
SET sift.test_limits = 'col_delta_max_pages=1';
UPDATE facts SET body = repeat(entity_id::text, 3000) WHERE entity_id BETWEEN 2 AND 5;
UPDATE facts_heap SET body = repeat(entity_id::text, 3000) WHERE entity_id BETWEEN 2 AND 5;
RESET sift.test_limits;
SELECT 'prefix', live_rows, dead_rows, dirty_rows, delta_bytes() > 0, same_rows() FROM sift.status('facts_idx');

INSERT INTO facts VALUES (102, 1, '{"v":1}', 'x');
INSERT INTO facts_heap VALUES (102, 1, '{"v":1}', 'x');
SET sift.test_dsm_fail = 'l0_slab_flush_skip';
UPDATE facts SET event_date = 2 WHERE entity_id = 102;
RESET sift.test_dsm_fail;
UPDATE facts_heap SET event_date = 2 WHERE entity_id = 102;
SELECT 'deferred', same_rows();
DROP INDEX facts_idx;
ALTER TABLE facts ALTER COLUMN body SET STORAGE EXTERNAL;
UPDATE facts SET body = repeat('a', 2500) WHERE entity_id = 1;
UPDATE facts_heap SET body = repeat('a', 2500) WHERE entity_id = 1;
CREATE INDEX facts_idx ON facts USING sift_col(entity_id, event_date, metrics, body)
 WITH (key_order='body', paths='metrics.v int4', track_changes='entity_id');
UPDATE facts SET metrics = '{"v":2}', body = body || '' WHERE entity_id = 1;
UPDATE facts_heap SET metrics = '{"v":2}', body = body || '' WHERE entity_id = 1;
SELECT 'ordering', delta_bytes() > 0, same_rows();
VACUUM facts;
SELECT same_rows(), count(*) = 0 FROM sift.check('facts_idx'::regclass);
SELECT count(*) = 5 AND bool_and(backend_visits > 0) AS visited FROM sift._test_phases()
WHERE phase_id = 'col.stage.update' AND unit = 'count' AND resource_id IN (
 'drain_updates.visits', 'flush_part.visits', 'queue_update.visits', 'take_update.visits', 'updates_end_sub.visits');
TRUNCATE facts, facts_heap;
ALTER TABLE facts ADD PRIMARY KEY (entity_id);
INSERT INTO facts VALUES (1, 0);
SET work_mem = '64kB';
PREPARE mixed AS INSERT INTO facts SELECT i, i FROM generate_series(1, 4096) i
 ON CONFLICT (entity_id) DO UPDATE SET event_date = excluded.event_date;
BEGIN;
SAVEPOINT undo;
EXECUTE mixed;
ROLLBACK TO undo;
SELECT 'rollback', count(*), sum(event_date) FROM facts;
EXECUTE mixed;
RELEASE undo;
COMMIT;
DEALLOCATE mixed;
INSERT INTO facts_heap SELECT i, i FROM generate_series(1, 4096) i;
SELECT 'mixed', same_rows();
REINDEX INDEX facts_idx;
UPDATE facts SET event_date = -event_date;
UPDATE facts_heap SET event_date = -event_date;
RESET work_mem;
SELECT 'spill', delta_bytes() > 0, same_rows();
SELECT delta_bytes() AS before \gset
UPDATE facts SET event_date = 0 WHERE entity_id % 3 = 1;
UPDATE facts_heap SET event_date = 0 WHERE entity_id % 3 = 1;
SELECT 'revisit', delta_bytes() > :before, same_rows();
DROP FUNCTION delta_bytes(), same_rows();
DROP TABLE facts, facts_heap;
DROP EXTENSION pg_sift_test, pg_sift;
