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
CREATE TABLE batches(id int PRIMARY KEY, entity int NOT NULL, doc jsonb NOT NULL);
INSERT INTO batches
SELECT i, (i - 1) / 128, jsonb_build_object('items', jsonb_build_array(
    jsonb_build_object('tag', 't' || i % 8, 'code', 'a', 'flag', 'x', 'score', i % 10),
    jsonb_build_object('tag', 't' || i % 8, 'code', 'a', 'flag', 'y', 'score', i % 7)))
FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE) batches;
CREATE INDEX batches_col ON batches USING sift_col(entity, id, doc)
    WITH (key_order = 'entity, id', preagg = 'off',
          paths = 'doc.items[]{tag astext, code astext, flag astext, score float8}');
CREATE INDEX batch_totals ON batches USING sift_preagg(entity)
    WITH (unnest = 'doc.items', dims = 'tag, code', element_enum = 'flag',
          measures = 'avg(score), count(score), buckets(score, 6, 8), per_fact',
          granularity = 'part', refresh = 'manual');
SELECT 'source', count(*) = 1, sum(granules) = 32 FROM sift.parts('batches_col');
SELECT $$SELECT entity, tag, code, count(DISTINCT id), round(avg(score)::numeric, 6) FROM
    (SELECT b.id, b.entity, i.tag, i.code, avg(i.score) score FROM batches b
     CROSS JOIN LATERAL jsonb_to_recordset(b.doc->'items') i(tag text, code text, flag text, score float8)
     WHERE i.score IS NOT NULL GROUP BY 1, 2, 3, 4) a GROUP BY 1, 2, 3$$ q \gset
DELETE FROM batches WHERE id = 1025;
VACUUM (FREEZE, ANALYZE) batches;
SELECT 'lag', pg_temp.derived_same(:'q');
SELECT 'one residual', (pg_temp.derived_plan(:'q') #>> '{Sift,Granules,Scanned}')::int <= 1;
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('batch_totals') \g /dev/null
SELECT 'one deletion', base_granules_decoded <= 1, base_rows_rescanned <= 128
FROM sift._test_f2_preagg_refresh_stats() CROSS JOIN sift._test_f2_preagg_dir_stats();
SELECT 'current', pg_temp.derived_same(:'q'), pg_temp.derived_clean('batch_totals');
DROP TABLE batches;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
