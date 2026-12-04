-- The in-place flip of a prebuilt scope summary that fails with a page of its record locked (sift.test_dsm_fail names scope_flip) gives the page back with the interrupt holdoff
-- its lock took: the build fails, and the session still takes the cancel of a statement timeout (a release that resumed a holdoff errfinish() had zeroed would hold every
-- interrupt of the backend off from then on, and abort an Assert-enabled server). The build without the fault publishes the summary.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.test_create_format1 = off;
\set VERBOSITY terse

CREATE TABLE entity_groups (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups SELECT e, 1 + (e * 31 + j * 13) % 30 FROM generate_series(1, 800) e, generate_series(0, 2) j WHERE j <= e % 3 ON CONFLICT DO NOTHING;
CREATE TABLE facts (id int PRIMARY KEY, entity_id int, metric int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 1 + (i * 7919) % 800, i % 1000 FROM generate_series(1, 20000) i;

SET sift.test_dsm_fail = 'scope_flip';
CREATE INDEX CONCURRENTLY facts_c ON facts USING sift_col (id, entity_id, metric) WITH (scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid');
RESET sift.test_dsm_fail;
SELECT indisvalid AS valid_after_failed_flip FROM pg_index WHERE indexrelid = 'facts_c'::regclass;
DROP INDEX facts_c;

SET statement_timeout = '100ms';
SELECT pg_sleep(5);
RESET statement_timeout;

CREATE INDEX CONCURRENTLY facts_c ON facts USING sift_col (id, entity_id, metric) WITH (scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid');
SELECT substring(sift._test_f2_scope_info('facts_c', 0) from 'prebuilt=[0-9/]+') AS flipped_patched_rebuilt;
SELECT count(*) AS problems FROM sift.check('facts_c');
DROP TABLE facts, entity_groups;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
