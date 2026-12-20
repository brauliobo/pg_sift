\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SELECT $$CREATE INDEX events_pa ON events USING sift_preagg(entity, date_trunc('month', day::timestamp), grp, region)
    WITH (unnest = 'scores.*', granularity = 'part', refresh = 'manual',
          measures = 'avg(value), count(value), count(distinct id), count(distinct entity), buckets(value, 6, 8)')$$ summary \gset
SELECT $$SELECT entity, m.key, count(*), count(DISTINCT id), count(DISTINCT entity), avg(m.value::float8)
    FROM events CROSS JOIN LATERAL jsonb_each_text(scores) m GROUP BY 1, 2$$ q \gset
\set rows 4096
\set span 4096

-- 16 codes: the groups of the part outgrow the memory share across granules
SET maintenance_work_mem = '64MB';
\set regions 16
\ir test/common/sql/col/f2/map_batches.sql
SELECT 'source', count(*) = 1, sum(granules) = 32 FROM sift.parts('events_col');
SET maintenance_work_mem = '1MB';
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
:summary;
SELECT 'one base pass', base_granules_decoded = 32 FROM sift._test_f2_preagg_refresh_stats();
SELECT 'spilled runs', bool_and(backend_visits > 0) AND count(*) = 2
FROM sift._test_phases()
WHERE phase_id = 'col.preagg.part_stream' AND unit = 'count' AND resource_id IN ('spill_run.visits', 'read_run.visits');
SELECT 'bounded scan', (pg_temp.derived_plan(:'q') #>> '{Sift,Granules,Scanned}')::int = 0;
SELECT 'parity', pg_temp.derived_same(:'q'), pg_temp.derived_clean('events_pa');
DROP TABLE events;

-- 250 codes: the groups of one granule alone outgrow the memory share
SET maintenance_work_mem = '64MB';
\set regions 250
\ir test/common/sql/col/f2/map_batches.sql
SET maintenance_work_mem = '1MB';
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
:summary;
SELECT 'wide granules one base pass', base_granules_decoded = 32 FROM sift._test_f2_preagg_refresh_stats();
-- 250 regions yields ~1 cell per raw element; raw is faster (4c432a73bd), so force the summary to check its bounded scan.
SET sift.agg_force = on;
SELECT 'wide granules bounded scan', (pg_temp.derived_plan(:'q') #>> '{Sift,Granules,Scanned}')::int = 0;
RESET sift.agg_force;
SELECT 'wide granules parity', pg_temp.derived_same(:'q'), pg_temp.derived_clean('events_pa');

-- helpers build ranges of an integer-coded part, each spilling its own runs, and answer like plain PostgreSQL
CREATE TABLE tallies(id int PRIMARY KEY, entity int, code int, value int);
INSERT INTO tallies SELECT i, 1 + (i - 1) / 128 % 16, i % 250, i % 7 FROM generate_series(1, 16384) i;
VACUUM (FREEZE, ANALYZE) tallies;
SET maintenance_work_mem = '64MB';
CREATE INDEX tallies_col ON tallies USING sift_col(entity, code, value) WITH (key_order = 'entity', preagg = 'off');
SET maintenance_work_mem = '1MB';
ALTER TABLE tallies SET (parallel_workers = 2);
SET max_parallel_maintenance_workers = 2;
CREATE INDEX tallies_pa ON tallies USING sift_preagg(entity, code)
    WITH (granularity = 'part', refresh = 'manual', measures = 'count(value), avg(value), max(value)');
RESET max_parallel_maintenance_workers;
SELECT 'helpers', workers_launched = 2 FROM sift._test_build_stats();
SELECT $$SELECT entity, code, count(value), avg(value), max(value) FROM tallies GROUP BY 1, 2$$ pq \gset
SELECT 'helpers bounded scan', (pg_temp.derived_plan(:'pq') #>> '{Sift,Granules,Scanned}')::int = 0;
SELECT 'helpers parity', pg_temp.derived_same(:'pq'), pg_temp.derived_clean('tallies_pa');
DROP TABLE tallies;

-- a refresh cancelled while it spills leaves no temporary file and the previous summary in place
UPDATE events SET scores = '{"a":7,"b":6,"c":1}' WHERE id % 97 = 0;
VACUUM (FREEZE, ANALYZE) events;
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT temp_files AS temp_before FROM pg_stat_database WHERE datname = current_database() \gset
SET maintenance_work_mem = '64kB';
SET sift.test_preagg_cancel_runs = 1000;
DO $$
BEGIN
	PERFORM sift.maintain('events_pa');
	RAISE EXCEPTION 'the refresh was not cancelled';
EXCEPTION WHEN query_canceled THEN
	NULL;
END $$;
RESET sift.test_preagg_cancel_runs;
SET maintenance_work_mem = '1MB';
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT 'cancelled spill', temp_files > :temp_before,
       NOT EXISTS (SELECT FROM pg_ls_tmpdir() WHERE name LIKE 'pgsql_tmp' || pg_backend_pid() || '.%')
FROM pg_stat_database WHERE datname = current_database();
SELECT 'cancelled parity', pg_temp.derived_same(:'q'), pg_temp.derived_clean('events_pa');

DROP TABLE events;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
