\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
-- A refresh that finds the summary current ends the work: it queues no other refresh, or the maintenance worker never stops.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
CREATE TABLE pairs (member_id int, group_id int, PRIMARY KEY (member_id, group_id));
INSERT INTO pairs SELECT i, i % 4 FROM generate_series(1, 64) i;
CREATE INDEX pairs_journal ON pairs USING sift_col (member_id, group_id) WITH (track_changes = 'ctid');
CREATE TABLE events (id int, member_id int NOT NULL, day timestamptz, amount int);
INSERT INTO events SELECT i, i % 64 + 1, timestamptz '2025-01-01 00:00+00' + i * interval '1 minute', i FROM generate_series(1, 2048) i;
VACUUM (FREEZE, ANALYZE) events, pairs;
CREATE INDEX events_col ON events USING sift_col (id, member_id, day, amount)
	WITH (key_order = 'member_id, day', track_changes = 'ctid', scope = 'group_id: member_id -> pairs(member_id, group_id)');
SELECT sift._test_maint_workers_hold(64) \g /dev/null
SELECT sift._test_f2_scope_refresh('events_col') \g /dev/null
SELECT enqueued FROM sift._test_maint_rel_stats('events_col', true, 'scope_refresh') \g /dev/null
SET sift.async_maintenance = on;
SELECT 'current', sift._test_f2_scope_refresh('events_col');
SELECT 'queued', enqueued FROM sift._test_maint_rel_stats('events_col', false, 'scope_refresh');
SELECT sift._test_maint_workers_hold(0) \g /dev/null
DROP TABLE events, pairs;
DROP EXTENSION pg_sift_test, pg_sift;
