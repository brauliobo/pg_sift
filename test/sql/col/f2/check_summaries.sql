\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
CREATE TABLE owners (member int NOT NULL, team int NOT NULL, deleted_at timestamp);
CREATE UNIQUE INDEX active ON owners (member, team) WHERE deleted_at IS NULL;
CREATE INDEX changes ON owners USING sift_col (member, team) WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;
INSERT INTO owners VALUES (1, 7, NULL), (2, 7, NULL), (3, 7, NULL), (1, 8, NULL), (3, 8, now());
CREATE TABLE visits (member int NOT NULL, day date, amount int);
INSERT INTO visits SELECT CASE WHEN i <= 8192 THEN 1 ELSE 2 + i % 2 END, date '2025-01-31' + i % 5, i FROM generate_series(1, 12000) i;
VACUUM (FREEZE, ANALYZE) visits, owners;
SET sift.test_scope_omit_members = on;
CREATE INDEX visits_scope ON visits USING sift_col (member, day, amount)
    WITH (scope = 'team: member -> owners(member, team) using active max_multiplicity(4)', track_changes = 'ctid', key_order = 'member, day');
RESET sift.test_scope_omit_members;
SELECT count(*) AS structural FROM sift.check('visits_scope', true, 10);
SELECT count(*) FILTER (WHERE detail LIKE 'team=7 total members stored 2 expected 3.%') AS total,
       count(*) FILTER (WHERE detail LIKE 'team=7 month %members stored 2 expected 3.%') AS months,
       count(*) FILTER (WHERE detail LIKE 'team=7 day %members stored 2 expected 3.%') AS days
FROM sift.check('visits_scope', summaries => true);
SELECT count(*) AS limited, bool_and(detail LIKE '%members%stored%expected%REINDEX%') AS distinct_errors
FROM sift.check('visits_scope', max_problems => 2, summaries => true);
\set VERBOSITY terse
SELECT sift.verify('visits_scope', summaries => true);
REINDEX INDEX visits_scope;
SELECT count(*) AS rebuilt FROM sift.check('visits_scope', summaries => true);
SET sift.agg_scope = off;
SELECT problem, detail LIKE '%planner used %' AS reason FROM sift.check('visits_scope', max_problems => 1, summaries => true);
SELECT count(*) FILTER (WHERE detail LIKE '% total expected %') AS totals,
       count(*) FILTER (WHERE detail LIKE '% month %expected %') AS months,
       count(*) FILTER (WHERE detail LIKE '% day %expected %') AS days
FROM sift.check('visits_scope', summaries => true) WHERE problem = 'scope summary unverified';
RESET sift.agg_scope;
BEGIN;
SET LOCAL sift.test_no_track = on;
DELETE FROM owners WHERE team = 7 AND member = 2;
SELECT count(*) FILTER (WHERE detail LIKE 'team=7 total rows stored %') AS counts,
       count(*) FILTER (WHERE detail LIKE 'team=7 total sum(amount) stored %') AS sums
FROM sift.check('visits_scope', summaries => true);
ROLLBACK;
INSERT INTO visits VALUES (2, '2025-03-01', 3);
DELETE FROM visits WHERE amount = 11;
UPDATE visits SET amount = -5 WHERE amount = 17;
UPDATE owners SET deleted_at = now() WHERE member = 1 AND team = 8;
SELECT count(*) AS pending FROM sift.check('visits_scope', true, 100, true);
SELECT sift.verify('visits_scope', true, true);
DROP TABLE visits;
CREATE TABLE facts (member int NOT NULL, day date, amount int, deleted_at timestamp);
INSERT INTO facts SELECT 1+i%3, date '2025-01-31' + i%5, i, CASE WHEN i%7 = 0 THEN now() END
FROM generate_series(1, 12000) i;
VACUUM (FREEZE, ANALYZE) facts;
CREATE INDEX facts_base ON facts USING sift_col (member, day, amount, deleted_at) WITH (key_order = 'member, day');
CREATE INDEX facts_scope ON facts USING sift_scope (member, day)
    WITH (base = 'facts_base', pairs = 'owners(member, team) using active', measures = 'amount') WHERE deleted_at IS NULL;
SELECT count(*) AS partial FROM sift.check('facts_scope', summaries => true);
DROP TABLE facts, owners;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
