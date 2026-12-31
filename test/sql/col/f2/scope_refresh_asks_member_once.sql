\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
-- A refresh that takes old rows out of a key looks up the pairs of a member once for each granule, not once for each row.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
CREATE TABLE pairs (member_id int, group_id int, PRIMARY KEY (member_id, group_id));
INSERT INTO pairs SELECT i, i % 8 FROM generate_series(1, 512) i;
CREATE INDEX pairs_journal ON pairs USING sift_col (member_id, group_id) WITH (track_changes = 'ctid');
CREATE TABLE events (id int, member_id int NOT NULL, day timestamptz, amount int);
INSERT INTO events SELECT i, i % 512 + 1, timestamptz '2025-01-01 00:00+00' + i * interval '1 minute', i FROM generate_series(1, 16384) i;
VACUUM (FREEZE, ANALYZE) events, pairs;
CREATE INDEX events_col ON events USING sift_col (id, member_id, day, amount)
	WITH (key_order = 'member_id, day', track_changes = 'ctid', scope = 'group_id: member_id -> pairs(member_id, group_id)');
SELECT sift._test_f2_scope_refresh('events_col') \g /dev/null
CREATE FUNCTION pg_temp.lookups() RETURNS bigint LANGUAGE sql AS $$
	SELECT COALESCE(sum(backend_visits), 0) FROM sift._test_phases() WHERE phase_id = 'scope.pair.ckpt_v2' AND resource_id = 'pck2_lookup.visits'
$$;
DELETE FROM pairs WHERE member_id <= 64;
SELECT pg_temp.lookups() AS before \gset
SELECT 'refreshed', sift._test_f2_scope_refresh('events_col', true);
SELECT pg_temp.lookups() - :before AS lookups \gset
SELECT 'fewer lookups than rows', :lookups < 16384;
SELECT group_id, count(*), sum(amount) FROM events JOIN pairs USING (member_id) GROUP BY 1 ORDER BY 1;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
SELECT group_id, count(*), sum(amount) FROM events JOIN pairs USING (member_id) GROUP BY 1 ORDER BY 1;
DROP TABLE events, pairs;
DROP EXTENSION pg_sift_test, pg_sift;
