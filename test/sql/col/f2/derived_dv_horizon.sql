\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.enable_agg = on;
SET sift.enable_scan = on;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE facts (id int PRIMARY KEY, grp int, v int) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, i % 4, i FROM generate_series(0, 4095) i;
CREATE INDEX facts_col ON facts USING sift_col (id, grp, v) WITH (key_order = 'id', track_changes = 'id');
VACUUM (FREEZE, ANALYZE) facts;
DELETE FROM facts WHERE id = 50;
VACUUM (INDEX_CLEANUP ON) facts;
DELETE FROM facts WHERE id = 51;
VACUUM (INDEX_CLEANUP ON) facts;
CREATE INDEX facts_pa ON facts USING sift_preagg (grp) INCLUDE (v)
 WITH (base = 'facts_col', refresh = 'manual', measures = 'count(*), sum(v)', granularity = 'part');
DELETE FROM facts WHERE id = 200;
VACUUM (INDEX_CLEANUP ON) facts;
\set q 'SELECT grp, count(*), sum(v) FROM facts GROUP BY grp'
-- Stored summaries normally flatten the tail. Move one mark back into a
-- live tail in the reader's private copy, leaving the stored index untouched.
SET sift.test_dsm_fail = 'preagg_dv_tail';
SELECT pg_temp.derived_same(:'q'), pg_temp.derived_plan(:'q')->>'Derived Index';
SELECT backend_visits > 0 FROM sift._test_phases()
 WHERE phase_id = 'col.preagg.overlay' AND resource_id = 'part_baseline.visits';
RESET sift.test_dsm_fail;
DROP TABLE facts;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
