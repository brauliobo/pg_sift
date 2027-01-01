\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE members (member bigint, grp int, PRIMARY KEY (member, grp));
INSERT INTO members SELECT i, i % 10 + 1 FROM generate_series(0, 99) i;
INSERT INTO members VALUES (4294967296, 1);
CREATE TABLE facts (id int, member bigint, day date, kind int, score int);
INSERT INTO facts
SELECT i, CASE WHEN i % 101 = 100 THEN 4294967296 ELSE i % 101 END, date '2025-01-01' + i % 60, i % 3, 1
FROM generate_series(1, 20200) i;
VACUUM (FREEZE, ANALYZE) facts, members;
CREATE INDEX facts_base ON facts USING sift_col (id, member, day, kind, score)
    WITH (key_order = 'member, day', preagg = 'off', track_changes = 'ctid');
CREATE INDEX facts_scope ON facts USING sift_scope (member, day)
    WITH (base = 'facts_base', pairs = 'members(member, grp)', dims = 'kind', measures = 'score', refresh = 'manual');

SELECT $$SELECT kind, count(*), sum(score) FROM facts
WHERE member IN (SELECT member FROM members WHERE grp = 1) GROUP BY kind$$ AS q \gset
CREATE FUNCTION pg_temp.lagging() RETURNS boolean LANGUAGE sql AS $$
    SELECT EXISTS (SELECT FROM sift.health('facts_scope') WHERE check_name = 'derived_lag')
$$;
SELECT 'initial', pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'facts_scope'), pg_temp.lagging();
ALTER TABLE members DISABLE TRIGGER ALL;
UPDATE members SET grp = 2 WHERE member = 0;
SELECT 'zero', pg_temp.lagging(), pg_temp.derived_same(:'q');
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null
SELECT 'maintained', pg_temp.lagging(), pg_temp.derived_same(:'q');
UPDATE members SET grp = 2 WHERE member = 4294967296;
SELECT 'wide', pg_temp.lagging(), pg_temp.derived_same(:'q');
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null
SELECT 'maintained', pg_temp.lagging(), pg_temp.derived_same(:'q');
DROP TABLE facts, members;
DROP EXTENSION pg_sift_test, pg_sift;
