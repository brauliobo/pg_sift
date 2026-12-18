\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
CREATE TABLE events (id int PRIMARY KEY, grp int, val int);
INSERT INTO events SELECT i, i % 8, i % 17 FROM generate_series(1, 2048) i;
VACUUM (FREEZE, ANALYZE) events;
CREATE INDEX events_base ON events USING sift_col (id, grp, val) WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
CREATE INDEX events_roll ON events USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'granule', refresh = 'async');
SELECT sift._test_maint_workers_hold(64) > 0;
SET sift.async_maintenance = on;
CREATE FUNCTION pg_temp.requests() RETURNS bigint LANGUAGE sql AS $$ SELECT enqueued FROM sift._test_maint_rel_stats('events_roll', false) $$;
SELECT count(*) = 1 AS watching FROM sift._test_maint_rel_stats('events_roll', true);
BEGIN;
SAVEPOINT a;
INSERT INTO events SELECT i, i % 8, i % 17 FROM generate_series(2049, 4096) i;
SELECT sift._test_f2_stage_flush('events_base') \g /dev/null
ROLLBACK TO a;
COMMIT;
SELECT 'rolled back', pg_temp.requests();
BEGIN;
SAVEPOINT a;
INSERT INTO events SELECT i, i % 8, i % 17 FROM generate_series(4097, 4196) i;
SAVEPOINT b;
INSERT INTO events SELECT i, i % 8, i % 17 FROM generate_series(4197, 6244) i;
RELEASE b;
SELECT sift._test_f2_stage_flush('events_base') \g /dev/null
ROLLBACK TO a;
COMMIT;
SELECT 'released child of a rolled-back savepoint', pg_temp.requests();
BEGIN;
INSERT INTO events SELECT i, i % 8, i % 17 FROM generate_series(6245, 6344) i;
SAVEPOINT a;
INSERT INTO events SELECT i, i % 8, i % 17 FROM generate_series(6345, 8392) i;
SELECT sift._test_f2_stage_flush('events_base') \g /dev/null
ROLLBACK TO a;
COMMIT;
SELECT 'committed rows beside rolled-back ones', pg_temp.requests();
SET sift.async_maintenance = off;
SELECT sift._test_maint_workers_hold(0) \g /dev/null
SELECT 'rows', count(*) FROM events;
SELECT 'maintained', status FROM sift.maintain('events_roll');
SELECT 'same answer', pg_temp.derived_same('SELECT grp, count(*), sum(val) FROM events GROUP BY grp ORDER BY grp');
SELECT 'checks', count(*) FROM sift.check('events_roll', true);
DROP TABLE events;
SELECT bool_and(backend_visits > 0) AND count(*) = 2 AS owners
FROM sift._test_phases()
WHERE phase_id = 'col.derived.demand' AND unit = 'count' AND resource_id IN ('aborted_rows.visits', 'flushed_rows.visits');
DROP EXTENSION pg_sift_test, pg_sift;
