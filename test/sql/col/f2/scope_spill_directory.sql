\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=16,scope_build_mem_min=786432,scope_pool_inline=4096,scope_spill_blk=1024';
SET maintenance_work_mem = '8MB';

CREATE TABLE members (member int, grp int, PRIMARY KEY (member, grp));
INSERT INTO members SELECT i, i % 4 FROM generate_series(0, 63) i;
VACUUM (FREEZE, ANALYZE) members;
CREATE INDEX members_journal ON members USING sift_col (member, grp) WITH (track_changes = 'ctid');
CREATE TABLE facts WITH (parallel_workers = 2) AS
SELECT i AS id, i % 64 AS member, date '2025-01-01' AS day, i % 5 AS kind,
	CASE WHEN i % 11 <> 0 THEN i % 97 - 48 END AS amount
FROM generate_series(1, 16384) i;
VACUUM (FREEZE, ANALYZE) facts;
CREATE INDEX facts_base ON facts USING sift_col (day, id, member, kind, amount)
WITH (key_order = 'day, id', time_slice = '1 day', preagg = 'off', track_changes = 'ctid');

SET max_parallel_maintenance_workers = 2;
SET sift.test_par_workers = 0;
CREATE INDEX facts_scope ON facts USING sift_scope (member, day)
WITH (base = 'facts_base', pairs = 'members(member, grp)', dims = 'kind', measures = 'amount');
SELECT 'parallel scope', current_setting('sift.test_par_workers'), pg_temp.derived_clean('facts_scope');
\set q 'SELECT kind, count(*), sum(amount) FROM facts WHERE member IN (SELECT member FROM members WHERE grp = 1) GROUP BY kind'
SELECT 'stored summary', pg_temp.derived_uses(plan, 'facts_scope'),
	jsonb_path_exists(plan, '$.**."Scope Source" ? (@ == "Stored summary")'), pg_temp.derived_same(:'q')
FROM (SELECT pg_temp.derived_plan(:'q') AS plan) p;

DROP TABLE facts, members;
DROP EXTENSION pg_sift_test, pg_sift;
