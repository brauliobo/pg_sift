\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_limits = 'f2_granule_rows=64,scope_build_mem_min=1048576,scope_pool_inline=12288';

CREATE TABLE links (member int, grp int, PRIMARY KEY (member, grp));
INSERT INTO links SELECT i, i % 4 FROM generate_series(0, 63) i;
CREATE TABLE facts (id int, member int, day date, score int, active bool);
INSERT INTO facts SELECT i, i % 64, date '2025-01-01' + greatest(0, (i-1)/64 - 64), i % 23, i % 7 <> 0
	FROM generate_series(1, 81*64) i;
VACUUM (FREEZE, ANALYZE) facts, links;
CREATE INDEX facts_base ON facts USING sift_col (id, member, day, score, active)
	WITH (key_order = 'day, id', time_slice = '1 day', preagg = 'off', track_changes = 'ctid');
SELECT count(*), sum(granules), max(granules) FROM sift.parts('facts_base') WHERE level > 0;

SET maintenance_work_mem = '6MB';
SELECT count(*) FROM sift._test_mem_highwater(true) \gset
CREATE INDEX facts_scope ON facts USING sift_scope (member, day)
	WITH (base = 'facts_base', pairs = 'links(member, grp)', measures = 'score', refresh = 'manual') WHERE active;
SELECT count(*) = 2 AND bool_and(peak BETWEEN 1 AND 262144) AS bounded
	FROM sift._test_mem_highwater() WHERE scope IN ('scope_manifest', 'scope_serial_scan');

SET sift.agg_force = on;
SELECT $$SELECT count(*), sum(score) FROM facts JOIN links USING (member) WHERE grp = 1 AND active$$ AS q \gset
SELECT pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'facts_scope'),
	pg_temp.derived_same(:'q'), pg_temp.derived_clean('facts_scope');

DROP TABLE facts, links;
DROP EXTENSION pg_sift_test, pg_sift;
