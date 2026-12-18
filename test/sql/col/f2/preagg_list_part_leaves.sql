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
SELECT $$SELECT entity, tag, code, count(DISTINCT id), round(avg(score)::numeric, 6) FROM
    (SELECT e.id, e.entity, i.tag, i.code, avg(i.score) score FROM events e
     CROSS JOIN LATERAL jsonb_to_recordset(e.doc->'items') i(tag text, code text, flag text, score float8)
     WHERE i.score IS NOT NULL GROUP BY 1, 2, 3, 4) a GROUP BY 1, 2, 3$$ q \gset
\set n 1
\ir test/common/sql/col/f2/list_leaves_cycle.sql
\set n 8
\ir test/common/sql/col/f2/list_leaves_cycle.sql
\set n 64
\ir test/common/sql/col/f2/list_leaves_cycle.sql
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
