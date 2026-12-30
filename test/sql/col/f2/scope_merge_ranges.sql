\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_limits = 'f2_granule_rows=64,scope_build_mem_min=1048576,scope_pool_inline=12288,scope_spill_blk=1024';

CREATE TABLE links (member int, grp int, PRIMARY KEY (member, grp));
INSERT INTO links SELECT i, i % 32 FROM generate_series(0, 63) i;
CREATE TABLE facts (id int, member int, day date, score int, active bool);
INSERT INTO facts SELECT i, i % 64, date '2025-01-01' + i % 7, i % 23, i % 7 <> 0
	FROM generate_series(1, 128*64 - 1) i;
VACUUM (FREEZE, ANALYZE) facts, links;
CREATE INDEX facts_base ON facts USING sift_col (id, member, day, score, active)
	WITH (key_order = 'day, id', preagg = 'off', track_changes = 'ctid');
ALTER TABLE facts SET (parallel_workers = 2);
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '32MB';
SET sift.test_par_workers = 0;
CREATE INDEX CONCURRENTLY facts_scope ON facts USING sift_scope (member, day)
	WITH (base = 'facts_base', pairs = 'links(member, grp)', measures = 'score', refresh = 'manual') WHERE active;
SELECT current_setting('sift.test_par_workers')::int = 2;
SELECT backend_visits > 0 FROM sift._test_phases()
WHERE phase_id = 'scope.build.merge' AND resource_id = 'collect_objects.visits' AND unit = 'count';

SET sift.agg_force = on;
SELECT $$SELECT count(*), sum(score) FROM facts JOIN links USING (member) WHERE grp = 1 AND active$$ AS q \gset
SELECT pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'facts_scope'),
	pg_temp.derived_same(:'q'), pg_temp.derived_clean('facts_scope');

SELECT bool_and(pg_temp.derived_same(format(
	'SELECT count(*), sum(score) FROM facts JOIN links USING (member) WHERE grp = %s AND active', g)))
	FROM generate_series(0, 31) g;

DROP TABLE facts, links;
DROP EXTENSION pg_sift_test, pg_sift;
