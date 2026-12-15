\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET maintenance_work_mem = '8MB';
SET max_parallel_maintenance_workers = 2;
SET sift.agg_force = on;

CREATE SCHEMA rc9_dir_g;
SET search_path = rc9_dir_g, public;

CREATE FUNCTION pg_temp.check_agg_parity(tbl text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
    diff_cnt bigint;
BEGIN
    EXECUTE format('CREATE TEMP TABLE pg_temp.sift_res ON COMMIT DROP AS SELECT grp, count(*) AS c, sum(val) AS s FROM %I GROUP BY grp', tbl);
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL enable_bitmapscan = off;
    EXECUTE format('CREATE TEMP TABLE pg_temp.pg_res ON COMMIT DROP AS SELECT grp, count(*) AS c, sum(val) AS s FROM %I GROUP BY grp', tbl);
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM pg_temp.sift_res EXCEPT ALL SELECT * FROM pg_temp.pg_res)
        UNION ALL
        (SELECT * FROM pg_temp.pg_res EXCEPT ALL SELECT * FROM pg_temp.sift_res)
    ) d;
    DROP TABLE pg_temp.sift_res, pg_temp.pg_res;
    RETURN diff_cnt = 0;
END $$;

CREATE FUNCTION pg_temp.check_proj_parity(tbl text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
    diff_cnt bigint;
BEGIN
    EXECUTE format('CREATE TEMP TABLE pg_temp.sift_res ON COMMIT DROP AS SELECT grp, id FROM %I WHERE grp IN (1, 5, 11)', tbl);
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL enable_bitmapscan = off;
    EXECUTE format('CREATE TEMP TABLE pg_temp.pg_res ON COMMIT DROP AS SELECT grp, id FROM %I WHERE grp IN (1, 5, 11)', tbl);
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM pg_temp.sift_res EXCEPT ALL SELECT * FROM pg_temp.pg_res)
        UNION ALL
        (SELECT * FROM pg_temp.pg_res EXCEPT ALL SELECT * FROM pg_temp.sift_res)
    ) d;
    DROP TABLE pg_temp.sift_res, pg_temp.pg_res;
    RETURN diff_cnt = 0;
END $$;

-- 1. Permanent 256-granule fixture (f2_granule_rows = 64 -> 16,384 rows)
CREATE TABLE facts (id int, grp int, val int);
INSERT INTO facts SELECT i, i % 16, (i % 100) + 1 FROM generate_series(1, 16384) i;
VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX facts_base ON facts USING sift_col (id, grp, val)
WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
CREATE INDEX facts_pa ON facts USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'granule', refresh = 'manual');

SELECT 'fixture_granules', count(*) = 1, sum(nrows) = 16384
FROM sift._test_f2_parts('facts_base', 1, NULL);

-- Dirty 6 granules spread across the 256-granule L1 part
DELETE FROM facts WHERE id IN (10, 2000, 5000, 9000, 12000, 15000);
VACUUM (FREEZE) facts;
SELECT 'dirty_before_1', dirty_granules FROM sift.status('facts_pa');

SELECT sift.stats_reset() \g /dev/null
SELECT 'maintain_1', NOT busy FROM sift.maintain('facts_pa');
SELECT 'par_1', workers_launched = 2 FROM sift._test_build_stats();
SELECT 'rescanned_1', value = 384 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT 'progress_1',
    max(launched) FILTER (WHERE resource_id = 'rows.done') = 2 AS launched_2,
    max(total) FILTER (WHERE resource_id = 'rows.done') = 384 AS decoded_384,
    max(total) FILTER (WHERE resource_id = 'rows.copied') + max(total) FILTER (WHERE resource_id = 'rows.carried') = 16000 AS reused_16000,
    max(total) FILTER (WHERE resource_id = 'bytes.written') > 0 AS wrote_bytes
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';
SELECT 'clean_1', dirty_granules = 0 FROM sift.status('facts_pa');
SELECT 'check_1', count(*) = 0 FROM sift.check('facts_pa', true);
SELECT 'parity_1', pg_temp.check_agg_parity('facts');

-- 2. Dirty only 2 granules in outer batches so middle batch is carried untouched
DELETE FROM facts WHERE id IN (20, 15500);
VACUUM (FREEZE) facts;
SELECT 'dirty_before_2', dirty_granules FROM sift.status('facts_pa');

SELECT sift.stats_reset() \g /dev/null
SELECT 'maintain_2', NOT busy FROM sift.maintain('facts_pa');
SELECT 'par_2', workers_launched >= 1 FROM sift._test_build_stats();
SELECT 'rescanned_2', value = 128 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT 'progress_2',
    max(total) FILTER (WHERE resource_id = 'rows.done') = 128 AS decoded_128,
    max(total) FILTER (WHERE resource_id = 'rows.carried') > 0 AS has_carried,
    max(total) FILTER (WHERE resource_id = 'rows.done') +
    max(total) FILTER (WHERE resource_id = 'rows.copied') +
    max(total) FILTER (WHERE resource_id = 'rows.carried') = 16384 AS total_accounted,
    max(total) FILTER (WHERE resource_id = 'bytes.written') > 0 AS wrote_bytes
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';
SELECT 'check_2', count(*) = 0 FROM sift.check('facts_pa', true);
SELECT 'parity_2', pg_temp.check_agg_parity('facts');

-- 3. Idempotent second sift.maintain(): 0 decoded rows, 0 written bytes
SELECT sift.stats_reset() \g /dev/null
SELECT 'maintain_noop', NOT busy FROM sift.maintain('facts_pa');
SELECT 'rescanned_noop', value = 0 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT 'progress_noop',
    max(total) FILTER (WHERE resource_id = 'rows.done') = 0 AS decoded_0,
    max(total) FILTER (WHERE resource_id = 'bytes.written') = 0 AS wrote_0
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';
SELECT 'workers_noop', last_bytes_written = 0 FROM sift.workers WHERE index = 'facts_pa'::regclass;

-- 4. Multi-part 256-granule fixture (4 partitions x 64 granules): carry 2 clean parts, rebuild 2 dirty parts in parallel
CREATE TABLE facts_mp (id int, grp int, val int);
CREATE INDEX facts_mp_base ON facts_mp USING sift_col (id, grp, val)
WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('facts_mp_base', 1, NULL, 3, 4096) \g /dev/null
INSERT INTO facts_mp SELECT i, i % 16, (i % 100) + 1 FROM generate_series(1, 16384) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts_mp;
SELECT sift._test_f2_stage_flush('facts_mp_base') \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('facts_mp_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('facts_mp_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM (SELECT * FROM sift._test_f2_partitions('facts_mp_base') WHERE l0_parts > 0) p
CROSS JOIN LATERAL sift._test_f2_compact('facts_mp_base', p.part_id, p.key_lo,
    ARRAY(SELECT part_gen FROM sift._test_f2_parts('facts_mp_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE c.done \g /dev/null

CREATE INDEX facts_mp_pa ON facts_mp USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'granule', refresh = 'manual');

-- Dirty 1 granule in partition 1 and 1 granule in partition 4; partitions 2 and 3 (8,192 rows) stay clean
DELETE FROM facts_mp WHERE id IN (10, 15000);
VACUUM (FREEZE) facts_mp;

SELECT sift.stats_reset() \g /dev/null
SELECT 'mp_pa_maintain', NOT busy FROM sift.maintain('facts_mp_pa');
SELECT 'mp_pa_progress',
    max(launched) FILTER (WHERE resource_id = 'rows.done') >= 1 AS par_launched,
    max(total) FILTER (WHERE resource_id = 'rows.done') = 128 AS decoded_128,
    max(total) FILTER (WHERE resource_id = 'rows.carried') >= 8192 AS carried_clean_parts,
    max(total) FILTER (WHERE resource_id = 'rows.done') +
    max(total) FILTER (WHERE resource_id = 'rows.copied') +
    max(total) FILTER (WHERE resource_id = 'rows.carried') = 16384 AS total_accounted
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';
SELECT 'mp_pa_check', count(*) = 0 FROM sift.check('facts_mp_pa', true);
SELECT 'mp_pa_parity', pg_temp.check_agg_parity('facts_mp');

-- 5. Multi-part projection parallel incremental refresh: carry 2 clean parts, rebuild 2 dirty parts in parallel
CREATE TABLE facts_proj_mp (id int, grp int, val int);
CREATE INDEX facts_proj_mp_base ON facts_proj_mp USING sift_col (id, grp, val)
WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('facts_proj_mp_base', 1, NULL, 3, 4096) \g /dev/null
INSERT INTO facts_proj_mp SELECT i, i % 16, (i % 100) + 1 FROM generate_series(1, 16384) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts_proj_mp;
SELECT sift._test_f2_stage_flush('facts_proj_mp_base') \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('facts_proj_mp_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('facts_proj_mp_base', p.part_id, p.key_lo) \g /dev/null
CREATE INDEX facts_mp_proj ON facts_proj_mp USING sift_proj (grp, id)
WITH (include = 'explicit', refresh = 'manual');

DELETE FROM facts_proj_mp WHERE (id <= 1024 AND id % 2 = 0) OR (id >= 15361 AND id % 2 = 0);
VACUUM (FREEZE) facts_proj_mp;

SELECT sift.stats_reset() \g /dev/null
SELECT 'mp_proj_maintain', NOT busy FROM sift.maintain('facts_mp_proj');
SELECT 'mp_proj_progress',
    max(launched) FILTER (WHERE resource_id = 'rows.done') >= 1 AS par_launched,
    max(total) FILTER (WHERE resource_id = 'rows.done') > 0 AND
    max(total) FILTER (WHERE resource_id = 'rows.done') < 8192 AS decoded_dirty_only,
    max(total) FILTER (WHERE resource_id = 'rows.carried') = 8192 AS carried_clean_parts
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';
SELECT 'mp_proj_check', count(*) = 0 FROM sift.check('facts_mp_proj', true);
SELECT 'mp_proj_parity', pg_temp.check_proj_parity('facts_proj_mp');

-- Idempotent second maintain on multi-part projection
SELECT 'mp_proj_noop', NOT busy FROM sift.maintain('facts_mp_proj');
SELECT 'mp_proj_noop_prog',
    max(total) FILTER (WHERE resource_id = 'rows.done') = 0,
    max(total) FILTER (WHERE resource_id = 'bytes.written') = 0
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate' AND phase_id = 'scan';

DROP SCHEMA rc9_dir_g CASCADE;
DROP EXTENSION pg_sift_test, pg_sift;
