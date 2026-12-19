\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET maintenance_work_mem = '1MB';
SET sift.agg_force = on;
CREATE SCHEMA incremental;
CREATE FUNCTION pg_temp.bounds(OUT width bigint, OUT reused bigint, OUT streamed bigint, OUT peak bigint)
RETURNS record AS '$libdir/pg_sift', 'sift_test_refresh_bounds' LANGUAGE C;
CREATE FUNCTION pg_temp.ledger_format(regclass, int DEFAULT 0) RETURNS int
AS '$libdir/pg_sift', 'sift_test_derived_format' LANGUAGE C;
CREATE FUNCTION pg_temp.older_baseline(regclass) RETURNS boolean
AS '$libdir/pg_sift', 'sift_test_derived_baseline' LANGUAGE C;
SET search_path = incremental, public;
\set parts 64
CREATE TABLE facts (id bigint, entity_id int);
CREATE INDEX base ON facts USING sift_col (id, entity_id)
WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('base', 1, NULL, :parts - 1, 1000) \g /dev/null
INSERT INTO facts
SELECT p * 1000 + i, i % 4
FROM generate_series(0, :parts - 1) p CROSS JOIN generate_series(1, 256) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts;
SELECT count(*) FROM sift._test_f2_partitions('base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('base') p
CROSS JOIN LATERAL sift._test_f2_compact('base', p.part_id, p.key_lo,
  ARRAY(SELECT part_gen FROM sift._test_f2_parts('base', p.part_id, p.key_lo) WHERE level = 0)) c WHERE c.done \g /dev/null
SELECT 'fixture', count(*), sum(nparts - l0_parts), sum(total_rows) FROM sift._test_f2_partitions('base');
SET enable_sort = off;
\i test/common/sql/col/proj/base.sql
CREATE INDEX detail ON facts USING sift_proj (entity_id, id) WITH (refresh = 'manual');
SELECT 'SELECT entity_id, id FROM facts ORDER BY entity_id, id' q \gset
SELECT * FROM sift._test_derived_requests() \gset before_
SELECT NOT busy FROM sift.maintain('detail');
SELECT 'fresh', l1_parts_walked = :before_l1_parts_walked FROM sift._test_derived_requests();
SELECT * FROM pg_temp.bounds() \g /dev/null
SELECT done FROM sift._test_f2_compact('base', 1, NULL,
    ARRAY(SELECT part_gen FROM sift._test_f2_parts('base', 1, NULL)), true);
SELECT NOT busy FROM sift.maintain('detail');
SELECT 'shift', reused >= 2, streamed = :parts, pg_temp.derived_same(:'q', true) FROM pg_temp.bounds();
SELECT 'keyed', pg_temp.ledger_format('detail');
CREATE TEMP TABLE original AS SELECT part_gen FROM sift.parts('detail');
SELECT 'chain', pg_temp.ledger_format('detail', 20);
SELECT pg_temp.derived_same(:'q', true), pg_temp.derived_clean('detail');
SELECT NOT busy FROM sift.maintain('detail');
SELECT 'upgraded', pg_temp.ledger_format('detail');
SELECT 'directory', pg_temp.ledger_format('detail', 21);
SELECT pg_temp.derived_same(:'q', true), pg_temp.derived_clean('detail');
SELECT NOT busy FROM sift.maintain('detail');
SELECT 'upgraded', pg_temp.ledger_format('detail'),
    NOT EXISTS (SELECT part_gen FROM original EXCEPT SELECT part_gen FROM sift.parts('detail'));
DROP TABLE original;
SELECT sift._test_maint_workers_hold(64) > 0;
SET sift.async_maintenance = on;
CREATE TEMP TABLE flushed AS SELECT backend_visits FROM sift._test_phases() WHERE phase_id = 'col.derived.demand' AND unit = 'count' AND resource_id = 'flushed_rows.visits';
SELECT * FROM sift._test_derived_requests() \gset before_
BEGIN;
INSERT INTO facts SELECT i * 1000 + 300, 1 FROM generate_series(0, 3) i;
SELECT sift._test_f2_stage_flush('base') \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('base', p.part_id, p.key_lo) \g /dev/null
SELECT 'partitions', p.backend_visits - f.backend_visits FROM sift._test_phases() p, flushed f
WHERE p.phase_id = 'col.derived.demand' AND p.unit = 'count' AND p.resource_id = 'flushed_rows.visits';
COMMIT;
SELECT 'requests', request_keys - :before_request_keys FROM sift._test_derived_requests();
SET sift.async_maintenance = off;
SELECT sift._test_maint_workers_hold(0) \g /dev/null
DROP TABLE facts, flushed;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE TABLE facts (id bigint, entity_id int);
INSERT INTO facts SELECT i, i % 4 FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE) facts;
CREATE INDEX base ON facts USING sift_col (id, entity_id) WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
CREATE INDEX detail ON facts USING sift_proj (entity_id, id) WITH (refresh = 'manual');
DELETE FROM facts WHERE id BETWEEN 1 AND 320;
VACUUM (FREEZE, INDEX_CLEANUP ON) facts;
SELECT NOT busy FROM sift.maintain('detail');
CREATE TEMP TABLE baseline AS SELECT part_gen FROM sift.parts('detail');
SELECT 'dense', min(rows), count(*) FROM sift.parts('detail');
SET maintenance_work_mem = '256kB';
CREATE INDEX summary ON facts USING sift_preagg (id) INCLUDE (entity_id)
WITH (granularity = 'granule', refresh = 'manual');
CREATE TEMP TABLE batches AS SELECT part_gen FROM sift.parts('summary');
DELETE FROM facts WHERE id = 321;
VACUUM (FREEZE, INDEX_CLEANUP ON) facts;
SELECT NOT busy FROM sift.maintain('detail');
SELECT 'overlay', NOT EXISTS (SELECT part_gen FROM sift.parts('detail') EXCEPT SELECT part_gen FROM baseline),
    pg_temp.derived_same(:'q', true), p_uses(:'q', 'detail'),
    pg_temp.derived_clean('base', 'detail');
SELECT NOT busy FROM sift.maintain('summary');
SELECT 'watermarks', pg_temp.older_baseline('detail'), pg_temp.older_baseline('summary'),
    (SELECT count(*) FROM batches) > 1,
    (SELECT count(*) FROM (SELECT part_gen FROM sift.parts('summary') EXCEPT TABLE batches) added) = 1,
    pg_temp.derived_same('SELECT id, sum(entity_id) FROM facts GROUP BY id'), pg_temp.derived_clean('summary');
SELECT * FROM sift._test_derived_requests() \gset before_
SELECT NOT busy FROM sift.maintain('summary');
SELECT 'validated', l1_parts_walked = :before_l1_parts_walked FROM sift._test_derived_requests();
DROP TABLE baseline, batches;
DROP SCHEMA incremental CASCADE;
DROP EXTENSION pg_sift_test, pg_sift;
