\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET maintenance_work_mem = '64MB';
\set n 12
\set width 8
\set slice '1 day'
\ir test/common/sql/col/f2/lookup_batches.sql
CREATE FUNCTION pg_temp.settle() RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN
	FOR i IN 1..20 LOOP
		IF NOT (SELECT more FROM pg_temp.refresh('totals', 10, 0)) THEN
			RETURN true;
		END IF;
	END LOOP;
	RETURN false;
END $$;
SELECT 'built', pg_temp.derived_same(:'q'), pg_temp.derived_clean('totals');
UPDATE links SET label = 'first' WHERE id = 100;
SELECT 'label lag', pg_temp.derived_same(:'q');
SELECT 'label', pg_temp.settle(), pg_temp.derived_same(:'q');
UPDATE links SET label = 'second' WHERE id = 100;
SELECT 'relabel', pg_temp.settle(), pg_temp.derived_same(:'q');
UPDATE links SET active = false WHERE id = 203;
SELECT 'excluded lag', pg_temp.derived_same(:'q');
SELECT 'excluded', pg_temp.settle(), pg_temp.derived_same(:'q');
DELETE FROM links WHERE id = 302;
SELECT 'deleted', pg_temp.settle(), pg_temp.derived_same(:'q');
INSERT INTO links VALUES (302, 'e3', 't2', 'a', 'back', 'b3', true);
SELECT 'present lag', pg_temp.derived_same(:'q');
SELECT 'present', pg_temp.settle(), pg_temp.derived_same(:'q');
UPDATE entities SET kind = 'e4' WHERE id = 2;
SELECT 'first hop lag', pg_temp.derived_same(:'q');
SELECT 'first hop', pg_temp.settle(), pg_temp.derived_same(:'q');
UPDATE links SET label = 'rolled' WHERE id = 401;
BEGIN;
SELECT 'rollback step', NOT busy FROM pg_temp.refresh('totals', 10, 0);
ROLLBACK;
SELECT 'rolled back', pg_temp.derived_same(:'q');
SELECT 'after rollback', pg_temp.settle(), pg_temp.derived_same(:'q');
UPDATE links SET label = label || '+' WHERE tag = 't1';
SELECT 'every payload lag', pg_temp.derived_same(:'q');
SELECT 'every payload', pg_temp.settle(), pg_temp.derived_same(:'q');
UPDATE links SET label = 'last' WHERE id = 500;
SELECT 'after fold', pg_temp.settle(), pg_temp.derived_same(:'q'), pg_temp.derived_clean('totals');
DROP TABLE facts, links, entities;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
