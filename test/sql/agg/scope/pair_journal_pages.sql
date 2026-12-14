\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
CREATE EXTENSION dblink;
SET sift.agg_force = on;
CREATE TABLE entity_parents (entity_id int NOT NULL, parent_id int NOT NULL, PRIMARY KEY (entity_id, parent_id)) WITH (autovacuum_enabled = false);
INSERT INTO entity_parents SELECT e, 1 + e % 9 FROM generate_series(1, 400) e;
INSERT INTO entity_parents SELECT e, 1 + (e + 4) % 9 FROM generate_series(1, 400) e WHERE e % 7 = 0;
INSERT INTO entity_parents SELECT e, 1 + e % 9 FROM generate_series(501, 1067) e;
CREATE TABLE events (id int PRIMARY KEY, entity_id int, event_date date, amount numeric(12,2), score float8, status int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, CASE WHEN i % 53 = 0 THEN NULL ELSE 1 + (i * 7919) % 400 END, DATE '2024-01-01' + i % 500, CASE WHEN i % 11 = 0 THEN NULL ELSE (i % 700) / 4.0 END,
	CASE WHEN i % 13 = 0 THEN NULL ELSE (i % 90) * 0.5 END, i % 5 FROM generate_series(1, 12000) i;
CREATE INDEX events_s ON events USING sift_col (id, entity_id, event_date, amount, score, status) WITH (key_order = 'entity_id, event_date', scope = 'parent_id: entity_id -> entity_parents(entity_id, parent_id)', track_changes = 'ctid');
ANALYZE events;
ANALYZE entity_parents;

CREATE FUNCTION pg_temp.journal_work(OUT pages bigint, OUT records bigint, OUT skipped bigint)
RETURNS record AS '$libdir/pg_sift', 'sift_test_journal_work' LANGUAGE C;
INSERT INTO entity_parents SELECT i, 5 FROM generate_series(2000, 6095) i;
\set q 'SELECT count(*), sum(e.amount) FROM events e JOIN entity_parents ep USING (entity_id) WHERE ep.parent_id = 4'
SELECT pg_temp.derived_same(:'q');
SELECT pages = 1, records < 256 FROM pg_temp.journal_work();
SELECT pg_temp.derived_plan(:'q')::text LIKE '%Sift Scope%';
SELECT pages = 1, records < 256, skipped >= 15 FROM pg_temp.journal_work();
INSERT INTO entity_parents VALUES (1, 17715);
INSERT INTO entity_parents SELECT i, 5 FROM generate_series(6100, 6600) i;
SELECT pg_temp.derived_same(:'q');
SELECT * FROM pg_temp.journal_work() \g /dev/null
SELECT pg_temp.derived_same(:'q');
SELECT pages = 2, skipped >= 15 FROM pg_temp.journal_work();
SELECT dblink_connect('writer', format('dbname=%L user=%L port=%L host=%L',
	current_database(), current_user, current_setting('port'), split_part(current_setting('unix_socket_directories'), ',', 1)));
SELECT dblink_exec('writer', 'BEGIN');
SELECT dblink_exec('writer', 'INSERT INTO entity_parents VALUES (4, 4)');
SELECT pg_temp.derived_same(:'q');
SELECT dblink_exec('writer', 'COMMIT');
SELECT dblink_disconnect('writer');
SELECT pg_temp.derived_same(:'q');
BEGIN;
INSERT INTO entity_parents VALUES (2, 4);
SELECT pg_temp.derived_same(:'q');
ROLLBACK;
SELECT pg_temp.derived_same(:'q');
REINDEX INDEX events_s;
INSERT INTO entity_parents VALUES (9, 8);
\set q 'SELECT count(*), sum(e.amount) FROM events e JOIN entity_parents ep USING (entity_id) WHERE ep.parent_id = 5'
SELECT pg_temp.derived_same(:'q');
SELECT * FROM pg_temp.journal_work() \g /dev/null
SELECT pg_temp.derived_same(:'q');
SELECT pages = 1, skipped >= 17 FROM pg_temp.journal_work();
SELECT bool_and(backend_visits > 0) AND count(*) = 4 FROM sift._test_phases()
WHERE phase_id = 'col.journal.prune' AND unit = 'count'
  AND resource_id IN ('journal_pages.visits', 'journal_begin.visits', 'journal_summary.visits', 'journal_next.visits');
DROP TABLE events, entity_parents;
DROP EXTENSION dblink, pg_sift_test, pg_sift;
