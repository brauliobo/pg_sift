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
CREATE FUNCTION pg_temp.section_rewrite(regclass, int, int) RETURNS text
    AS '$libdir/pg_sift', 'sift_test_check_rewrite' LANGUAGE C STRICT;
\set n 1000
CREATE TABLE items(id int PRIMARY KEY, entity int, trio int, grp int, doc jsonb);
INSERT INTO items
SELECT i, (i - 1) / :n, i / 3, i % 5, jsonb_build_object('a', 5, 'b', 8)
FROM generate_series(1, 8192) i;
VACUUM (FREEZE, ANALYZE) items;
CREATE INDEX items_col ON items USING sift_col(id, entity, trio, grp, doc)
    WITH (key_order = 'id', paths = 'doc.* float8', preagg = 'off');
CREATE INDEX items_pa ON items USING sift_preagg(entity)
    WITH (unnest = 'doc.*', measures = 'count(distinct trio), count(distinct grp)', granularity = 'part', refresh = 'manual');
SELECT $$SELECT entity, m.key, count(DISTINCT trio), count(DISTINCT grp)
    FROM items CROSS JOIN LATERAL jsonb_each_text(doc) m GROUP BY 1, 2$$ q \gset
SELECT $$SELECT m.key, count(DISTINCT trio), count(DISTINCT grp) FROM items CROSS JOIN LATERAL jsonb_each_text(doc) m GROUP BY 1$$ q_key \gset
SELECT 'stored', pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'items_pa');
-- a value held by three rows, and one held by 200, each lose a row
DELETE FROM items WHERE id = 4;
\ir test/common/sql/col/f2/packed_distinct_refresh.sql
-- a row is written again, leaving a value held by three rows for a new one
UPDATE items SET trio = 100000, doc = jsonb_build_object('a', 6, 'b', 8) WHERE id = 10;
\ir test/common/sql/col/f2/packed_distinct_refresh.sql
-- a summary written with 2-bit multiplicities (three or more) is still read, and refreshed into exact ones
SELECT 'older section', pg_temp.section_rewrite('items_pa', 8, 0) ~ '^v[5-7]->v[2-4]$';
SELECT 'older read', pg_temp.derived_same(:'q'), pg_temp.derived_same(:'q_key'), pg_temp.derived_clean('items_pa');
DELETE FROM items WHERE id = 7;
VACUUM (FREEZE, ANALYZE) items;
SELECT sift.maintain('items_pa') \g /dev/null
SELECT 'older refreshed', pg_temp.section_rewrite('items_pa', 8, 1) ~ '^v[5-8]$', pg_temp.derived_same(:'q'),
    pg_temp.derived_same(:'q_key'), pg_temp.derived_clean('items_pa');
DELETE FROM items WHERE id = 13;
\ir test/common/sql/col/f2/packed_distinct_refresh.sql
DROP TABLE items;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
