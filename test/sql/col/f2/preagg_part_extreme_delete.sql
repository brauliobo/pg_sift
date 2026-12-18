\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE TABLE events(id int PRIMARY KEY, entity int NOT NULL, score float8);
INSERT INTO events
SELECT i, (i - 1) / 128 % 4, CASE WHEN i = 1025 THEN 1000 WHEN i = 2050 THEN -5 WHEN i % 11 = 0 THEN NULL ELSE i % 10 END
FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE) events;
CREATE INDEX events_col ON events USING sift_col(entity, id, score) WITH (key_order = 'entity, id', preagg = 'off');
CREATE INDEX event_totals ON events USING sift_preagg(entity)
    WITH (measures = 'min(score), max(score), avg(score), count(score), count(*)', granularity = 'part', refresh = 'manual');
SELECT 'source', count(*) = 1, sum(granules) = 32 FROM sift.parts('events_col');
SELECT $$SELECT entity, min(score), max(score), round(avg(score)::numeric, 6), count(score), count(*) FROM events GROUP BY 1$$ q \gset
SELECT $$SELECT min(score), max(score), count(*) FROM events$$ total \gset
SELECT 'clean', pg_temp.derived_same(:'q'), (pg_temp.derived_plan(:'q') #>> '{Sift,Granules,Scanned}')::int = 0;
DELETE FROM events WHERE id IN (1025, 2050);
VACUUM (FREEZE, ANALYZE) events;
SELECT 'lag', pg_temp.derived_same(:'q'), pg_temp.derived_same(:'total'),
       (pg_temp.derived_plan(:'q') #>> '{Sift,Granules,Scanned}')::int <= 2,
       (pg_temp.derived_plan(:'total') #>> '{Sift,Granules,Scanned}')::int <= 2;
SELECT sift.maintain('event_totals') \g /dev/null
SELECT 'current', pg_temp.derived_same(:'q'), pg_temp.derived_same(:'total'), pg_temp.derived_clean('event_totals');
UPDATE events SET score = 2000 WHERE id = 3000;
DELETE FROM events WHERE id = 1030;
VACUUM (FREEZE, ANALYZE) events;
SELECT 'second lag', pg_temp.derived_same(:'q'), pg_temp.derived_same(:'total');
SELECT sift.maintain('event_totals') \g /dev/null
SELECT 'second current', pg_temp.derived_same(:'q'), pg_temp.derived_same(:'total'), pg_temp.derived_clean('event_totals');
DROP TABLE events;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
