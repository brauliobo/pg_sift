\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET maintenance_work_mem = '1MB';
SET sift.max_server_memory_usage = '64MB';
CREATE FUNCTION pg_temp.cache_credit() RETURNS bool
AS '$libdir/pg_sift', 'sift_test_cache_credit' LANGUAGE C;
SELECT 'credit', pg_temp.cache_credit();
CREATE FUNCTION pg_temp.bounds(OUT width bigint, OUT reused bigint, OUT streamed bigint, OUT peak bigint)
RETURNS record AS '$libdir/pg_sift', 'sift_test_refresh_bounds' LANGUAGE C;
CREATE TABLE readings (id bigint, label int, reading int);
CREATE INDEX readings_base ON readings USING sift_col (id, label, reading)
WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('readings_base', 1, NULL, 8, 5000) \g /dev/null
INSERT INTO readings SELECT b * 5000 + i, i % 4, i % 13
FROM generate_series(0, 8) b CROSS JOIN generate_series(1, 256) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) readings;
SELECT count(*) FROM sift._test_f2_partitions('readings_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('readings_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('readings_base') p
CROSS JOIN LATERAL sift._test_f2_compact('readings_base', p.part_id, p.key_lo,
  ARRAY(SELECT part_gen FROM sift._test_f2_parts('readings_base', p.part_id, p.key_lo) WHERE level = 0)) c WHERE c.done \g /dev/null
SELECT 'parts', sum(nparts - l0_parts) FROM sift._test_f2_partitions('readings_base');
SET sift.backend_cache_kb = 0;
SET enable_seqscan = off;
SET sift.enable_agg = off;
SELECT sift._test_f2_plan_cache(true) \g /dev/null
EXPLAIN (COSTS OFF) SELECT * FROM readings ORDER BY id \g /dev/null
SELECT 'cost', counts[5] = 0 FROM sift._test_f2_plan_cache(true) counts;
SELECT 'point', array_agg(id) FROM readings WHERE id = 42;
RESET enable_seqscan;
RESET sift.enable_agg;
RESET sift.backend_cache_kb;
CREATE INDEX readings_summary ON readings USING sift_preagg (label) INCLUDE (reading)
WITH (granularity = 'global', refresh = 'manual');
SELECT 'rollup', count(*) FROM sift.parts('readings_summary');
SELECT 'fan', width BETWEEN 2 AND 7, pg_temp.derived_same('SELECT label, sum(reading) FROM readings GROUP BY label')
FROM pg_temp.bounds();
SELECT 'released', sift._test_mem_admitted() = 0;
RESET sift.max_server_memory_usage;
DROP TABLE readings;
SET sift.test_limits = 'f2_granule_rows=100';
CREATE TABLE samples (id int PRIMARY KEY, v int, pad text) USING sift_table;
INSERT INTO samples SELECT i, i * 2, md5(i::text) FROM generate_series(1, 8000) i;
RESET sift.test_limits;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT 'samples', sum(v) FROM samples WHERE id IN (1, 1001, 2001, 4001, 6001, 7999);
RESET enable_seqscan;
RESET enable_bitmapscan;
SELECT 'visits', count(*) = 2 AND bool_and(backend_visits > 0) FROM sift._test_phases()
WHERE phase_id = 'core.cache.point' AND unit = 'count' AND resource_id IN (
  'amcostestimate.visits',
  'granule_idle.visits');
DROP TABLE samples;
DROP EXTENSION pg_sift_test, pg_sift;
