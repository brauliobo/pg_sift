\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
\ir test/common/sql/col/f2/work_bounds.sql
\ir test/common/sql/col/f2/mixed.sql
SET plan_cache_mode = force_generic_plan;
PREPARE totals AS SELECT count(*), sum(id), sum(v) FROM mixed;
EXECUTE totals;
ALTER TABLE mixed DETACH PARTITION leaf1;
EXECUTE totals;
DROP INDEX col1;
SET sift.test_create_format1 = off;
CREATE INDEX col1 ON leaf1 USING sift_col (id,v);
ALTER TABLE mixed ATTACH PARTITION leaf1 FOR VALUES FROM (512) TO (1024);
UPDATE mixed SET v = -v WHERE id BETWEEN 510 AND 515;
EXECUTE totals;
SELECT pg_temp.derived_same(:'q'), pg_temp.derived_clean('col0','col1','col2','col3');
DEALLOCATE totals;
DROP TABLE mixed;
DROP EXTENSION pg_sift_test, pg_sift;
