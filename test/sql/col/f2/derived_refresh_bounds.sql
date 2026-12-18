\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET maintenance_work_mem = '1MB';
SET sift.agg_force = on;
CREATE SCHEMA refresh_bounds;
CREATE FUNCTION pg_temp.bounds(OUT width bigint, OUT reused bigint, OUT streamed bigint, OUT peak bigint)
RETURNS record AS '$libdir/pg_sift', 'sift_test_refresh_bounds' LANGUAGE C;
SET search_path = refresh_bounds, public;
\set parts 48
CREATE TABLE facts (id bigint PRIMARY KEY, k bigint NOT NULL, kind int, amount int);
CREATE INDEX base ON facts USING sift_col (id, k, kind, amount)
WITH (key_order = 'k', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('base', 1, NULL, :parts - 1, 1000) \g /dev/null
INSERT INTO facts
SELECT p * 1000 + i, p * 1000 + i, i % 4, i
FROM generate_series(0, :parts - 1) p CROSS JOIN generate_series(1, 256) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts;
SELECT count(*) FROM sift._test_f2_partitions('base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('base') p
CROSS JOIN LATERAL sift._test_f2_compact('base', p.part_id, p.key_lo,
  ARRAY(SELECT part_gen FROM sift._test_f2_parts('base', p.part_id, p.key_lo) WHERE level = 0)) c WHERE c.done \g /dev/null
SELECT 'fixture', count(*), sum(nparts - l0_parts), sum(total_rows) FROM sift._test_f2_partitions('base');
CREATE INDEX summary ON facts USING sift_preagg (kind) INCLUDE (amount) WITH (granularity = 'global', refresh = 'manual');
SELECT 'global', pg_temp.derived_same('SELECT kind, sum(amount) FROM facts GROUP BY kind');
CREATE INDEX partial_sum ON facts USING sift_preagg (kind) INCLUDE (amount) WITH (granularity = 'part', refresh = 'manual');
CREATE INDEX detail ON facts USING sift_proj (kind, id) WITH (include = 'explicit', refresh = 'manual');
SELECT 'fan', width BETWEEN 2 AND 16 FROM pg_temp.bounds();
SELECT sift._test_maint_workers_hold(64) > 0;
SET sift.async_maintenance = on;
SELECT * FROM sift._test_derived_requests() \gset before_
BEGIN;
INSERT INTO facts SELECT i * 1000 + 300, i * 1000 + 300, 1, 7 FROM generate_series(0, 47) i;
SELECT sift._test_f2_stage_flush('base') \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('base', p.part_id, p.key_lo) \g /dev/null
COMMIT;
SELECT 'base requests', request_keys - :before_request_keys FROM sift._test_derived_requests();
SET sift.async_maintenance = off;
SELECT sift._test_maint_workers_hold(0) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('base') p
CROSS JOIN LATERAL sift._test_f2_compact('base', p.part_id, p.key_lo,
  ARRAY(SELECT part_gen FROM sift._test_f2_parts('base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.part_id = 1 AND c.done \g /dev/null
SELECT NOT busy FROM sift.maintain('detail');
SELECT 'projection', reused > 0, streamed >= 48 FROM pg_temp.bounds();
SELECT NOT busy FROM sift.maintain('partial_sum');
SELECT 'part', reused > 0, streamed >= 48 FROM pg_temp.bounds();
DELETE FROM facts WHERE id % 1000 = 1;
VACUUM (FREEZE) facts;
SELECT NOT busy FROM sift.maintain('summary');
SELECT NOT busy FROM sift.maintain('detail');
SELECT 'retire', streamed >= 48, peak = 1 FROM pg_temp.bounds();
SELECT 'refresh', pg_temp.derived_clean('summary', 'detail'),
       pg_temp.derived_same('SELECT kind, sum(amount) FROM facts GROUP BY kind'),
       pg_temp.derived_same('SELECT kind, id FROM facts WHERE kind = 2');
SELECT 'owners', bool_and(backend_visits > 0) AND count(*) = 27
FROM sift._test_phases()
WHERE phase_id = 'col.derived.stream' AND unit = 'count' AND resource_id IN (
    'build_parts.visits',
    'capture_epochs.visits',
    'contrib_tree_finish.visits',
    'derived_flush_requests.visits',
    'visit_derived_deps.visits',
    'derived_note_prev_tail.visits',
    'derived_request_for_base_part.visits',
    'layout.visits',
    'preagg_mark_global_members.visits',
    'preagg_verdict.visits',
    'read_epochs.visits',
    'read_node.visits',
    'write_epochs.visits',
    'derived_dir_write.visits',
    'derived_lower.visits',
    'derived_same_records.visits',
    'derived_source_current.visits',
    'derived_sources.visits',
    'global_merge.visits',
    'merge_opened_parts.visits',
    'preagg_index_finish.visits',
    'read_ledger.visits',
    'read_run.visits',
    'record_at.visits',
    'retire_records.visits',
    'retirement_diff.visits',
    'source_record.visits',
    'unchanged_sources.visits');
SET maintenance_work_mem = '64MB';
CREATE TABLE readings (id bigint, sensor int, label text COLLATE "C", reading int);
CREATE INDEX readings_base ON readings USING sift_col (id, sensor, label, reading)
WITH (key_order = 'id', preagg = 'off');
DO $$ BEGIN
    FOR b IN 0 .. 17 LOOP
        INSERT INTO readings SELECT b * 4096 + i, i % 5,
            (ARRAY['amber', 'citrus', 'elm', 'marble', 'river'])[1 + i % 5] || chr(97 + b), i % 13
        FROM generate_series(1, 4096) i;
        COMMIT;
    END LOOP;
END $$;
CREATE INDEX readings_summary ON readings USING sift_preagg (label) INCLUDE (reading)
WITH (granularity = 'global');
VACUUM (FREEZE, ANALYZE) readings;
SELECT 'SELECT label, sum(reading), count(*) FROM readings GROUP BY label' q \gset
SELECT 'dictionary', width BETWEEN 2 AND 16, streamed > width,
       pg_temp.derived_same(:'q'), jsonb_path_query_first(pg_temp.derived_plan(:'q'), '$.**."Global Rollups Used"')
FROM pg_temp.bounds();
DROP SCHEMA refresh_bounds CASCADE;
DROP EXTENSION pg_sift_test, pg_sift;
