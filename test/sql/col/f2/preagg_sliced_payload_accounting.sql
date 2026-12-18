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
CREATE TABLE metrics(id bigint PRIMARY KEY, entity int, day date, grp smallint, region text, scores jsonb);
INSERT INTO metrics
SELECT i, (i - 1) / 128, DATE '2025-01-01', i % 4, chr(65 + i % 16),
       jsonb_build_object('a', i % 10, 'b', i % 9, 'c', i % 7, 'd', i % 8)
FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE) metrics;
CREATE INDEX metrics_col ON metrics USING sift_col(entity, day, id, grp, region, scores)
    WITH (key_order = 'entity, day', paths = 'scores.* float8', preagg = 'off');
CREATE INDEX grouped ON metrics USING sift_preagg(entity, date_trunc('month', day::timestamp), grp, region)
    WITH (unnest = 'scores.*', measures = 'avg(value), count(distinct id), buckets(value, 6, 8)',
          granularity = 'granule', refresh = 'manual');
SELECT raw_bytes AS baseline FROM sift._test_f2_preagg_storage_breakdown('grouped') \gset
DROP INDEX grouped;
CREATE INDEX grouped ON metrics USING sift_preagg(entity, date_trunc('month', day::timestamp), grp, region)
    WITH (unnest = 'scores.*', granularity = 'granule', refresh = 'manual',
          measures = 'avg(value), count(distinct id), count(distinct entity), buckets(value, 6, 8)');
SELECT 'dimension state', raw_bytes = :baseline FROM sift._test_f2_preagg_storage_breakdown('grouped');
SELECT $$SELECT m.key, count(DISTINCT id), count(DISTINCT entity), round(avg(m.value::float8)::numeric, 6)
    FROM metrics CROSS JOIN LATERAL jsonb_each_text(scores) m GROUP BY 1$$ q \gset
SELECT 'exact', pg_temp.derived_same(:'q');
UPDATE metrics SET scores = '{"a":5,"b":9}' WHERE id = 1025;
VACUUM (FREEZE, ANALYZE) metrics;
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('grouped') \g /dev/null
SELECT 'one update', base_granules_decoded <= 1, prior_payload_opens <= 1
FROM sift._test_f2_preagg_refresh_stats() CROSS JOIN sift._test_f2_preagg_dir_stats();
CREATE FUNCTION pg_temp.physical_once() RETURNS TABLE(parts bool, bytes bool) LANGUAGE sql AS $$
    SELECT bool_and(parts = (SELECT count(*) FROM sift.parts('grouped'))),
           sum(stored_bytes) <= (SELECT sum(bytes) FROM sift.col_sections('grouped', true) WHERE section = 'preagg')
    FROM sift._test_f2_preagg_storage_breakdown('grouped')
$$;
SELECT 'physical', * FROM pg_temp.physical_once();
SELECT 'current', pg_temp.derived_same(:'q'), pg_temp.derived_clean('grouped');
UPDATE metrics SET scores = '{"c":1}' WHERE id IN (1, 4096);
UPDATE metrics SET scores = '{"a":2,"d":7}' WHERE id = 1025;
VACUUM (FREEZE, ANALYZE) metrics;
SELECT sift.maintain('grouped') \g /dev/null
SELECT 'edges and resplit', * FROM pg_temp.physical_once();
SELECT 'edges current', pg_temp.derived_same(:'q'), pg_temp.derived_clean('grouped');
REINDEX INDEX grouped;
SELECT 'rebuilt', * FROM pg_temp.physical_once();
SELECT 'rebuilt current', pg_temp.derived_same(:'q'), pg_temp.derived_clean('grouped');
DROP TABLE metrics;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
