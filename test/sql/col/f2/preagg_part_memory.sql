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
\set rows 4096
\set span 4096
\set regions 16
\ir test/common/sql/col/f2/map_batches.sql
SELECT 'source', count(*) = 1, sum(granules) = 32 FROM sift.parts('events_col');
SET maintenance_work_mem = '1MB';
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
CREATE INDEX events_pa ON events USING sift_preagg(entity, date_trunc('month', day::timestamp), grp, region)
    WITH (unnest = 'scores.*', granularity = 'part', refresh = 'manual',
          measures = 'avg(value), count(value), count(distinct id), count(distinct entity), buckets(value, 6, 8)');
SELECT 'one base pass', base_granules_decoded = 32 FROM sift._test_f2_preagg_refresh_stats();
SELECT 'spilled runs', bool_and(backend_visits > 0) AND count(*) = 2
FROM sift._test_phases()
WHERE phase_id = 'col.preagg.part_stream' AND unit = 'count' AND resource_id IN ('spill_run.visits', 'read_run.visits');
SELECT $$SELECT entity, m.key, count(*), count(DISTINCT id), count(DISTINCT entity), avg(m.value::float8)
    FROM events CROSS JOIN LATERAL jsonb_each_text(scores) m GROUP BY 1, 2$$ q \gset
SELECT 'bounded scan', (pg_temp.derived_plan(:'q') #>> '{Sift,Granules,Scanned}')::int = 0;
SELECT 'parity', pg_temp.derived_same(:'q'), pg_temp.derived_clean('events_pa');
DROP TABLE events;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
