-- Pillar 1 regression gate: Format 2 staged build (in-RAM serial & parallel ranged staging,
-- overflow spill with multi-pass k > fanin reduction, monotonic fast path, Zipf skew, and compression).
\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
-- small tables that still split into several key ranges in a parallel build
SET sift.test_limits = 'par_range_granules=1';
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE FUNCTION layout_check(idx regclass, expected_rows bigint)
RETURNS TABLE(partitioned bool, disjoint bool, bounded_parts bool, low_overlap bool, all_rows bool) LANGUAGE sql AS $$
	WITH partns AS (
		SELECT p.part_id, p.key_lo AS part_key_lo, min(d.key_lo) AS lo, max(d.key_hi) AS hi, sum(d.nrows) AS nrows
		FROM sift._test_f2_partitions(idx) p,
		     LATERAL sift._test_f2_parts(idx, p.part_id, p.key_lo) d
		GROUP BY p.part_id, p.key_lo
	), ordered AS (
		SELECT lo, hi, nrows, lag(hi) OVER (ORDER BY part_key_lo NULLS FIRST) AS prev_hi
		FROM partns
	), parts AS (
		SELECT p.part_id, d.part_gen, d.key_lo, d.key_hi
		FROM sift._test_f2_partitions(idx) p,
		     LATERAL sift._test_f2_parts(idx, p.part_id, p.key_lo) d
	), ov AS (
		SELECT coalesce(avg((SELECT count(*)::float8 FROM parts b
		                     WHERE b.part_id = a.part_id AND a.key_lo <= b.key_hi AND b.key_lo <= a.key_hi)), 1.0) AS depth
		FROM parts a
	)
	SELECT (SELECT count(*) >= 2 FROM partns),
	       (SELECT coalesce(bool_and(prev_hi < lo), true) FROM ordered WHERE prev_hi IS NOT NULL),
	       (SELECT count(*) FROM parts) <= 2 * (SELECT count(*) FROM partns),
	       (SELECT depth <= 1.5 FROM ov),
	       (SELECT coalesce(sum(nrows), 0) = expected_rows FROM partns)
$$;

-- 1a. Wide JSONB (~1.5 KB/row) with narrow paths + key_order: serial & parallel in-RAM staging (0 temp bytes, 0 seeks).
CREATE TABLE events (
	id bigint,
	tenant_id int,
	event_date date,
	value_num float8,
	doc jsonb
) WITH (autovacuum_enabled = false, parallel_workers = 2);

INSERT INTO events
SELECT i,
       (i * 773) % 400 + 1,
       date '2025-01-01' + ((i * 97) % 180),
       (i % 5000) / 10.0,
       jsonb_build_object(
           'status', (ARRAY['new', 'open', 'closed', 'paused'])[1 + i % 4],
           'kind', 'k-' || (i % 25),
           'val', i % 100,
           'items', jsonb_build_array(
               jsonb_build_object('type', 't-' || (i % 7)),
               jsonb_build_object('type', 't-' || ((i + 1) % 7))
           ),
           'blob', repeat(md5(i::text), 40)
       )
FROM generate_series(1, 40000) i;
VACUUM (FREEZE, ANALYZE) events;

-- Serial in-RAM ranged staging
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '4MB';
SET temp_file_limit = '0';
CREATE INDEX events_ser_idx ON events USING sift_col (tenant_id, event_date, value_num, doc)
	WITH (key_order = 'tenant_id, event_date',
	      paths = 'doc.status text, doc.kind text, doc.val int, doc.items[]{type text}');

SELECT ambuild_temp_bytes = 0 AS zero_bytes,
       ambuild_temp_files = 0 AS zero_files,
       stage_evictions = 0 AS zero_evictions,
       buf_file_seeks = 0 AS zero_seeks,
       spilled_slices = 0 AS zero_spilled,
       partitions >= 2 AS multi_part,
       parts_written <= 2 * partitions AS bounded_parts_written,
       workers_launched = 0 AS serial_build,
       stage_chunks_encoded > 0 AND stage_chunks_encoded = stage_chunks_decoded AS chunks_matched,
       NOT sample_monotonic AS not_monotonic
FROM sift._test_build_stats();
SELECT * FROM layout_check('events_ser_idx', 40000);
SELECT compression_ratio >= 1.5 AS good_ratio, b_per_row <= 80 AS compact_bpr
FROM sift.status('events_ser_idx');
SELECT sum(for_chunks + pack_chunks + codec_chunks) > 0 AS encoded_chunks,
       sum(dict_bytes) > 0 AS has_dicts
FROM sift.col_leaves('events_ser_idx');
SELECT count(*) = 0 AS check_clean FROM sift.check('events_ser_idx', true);
SELECT sift._test_f2_check_keys('events_ser_idx') ~ ' exact$' AS keys_exact;
SELECT sift_helpers.f2_same('SELECT id, tenant_id FROM events WHERE tenant_id = 42 AND doc->>''status'' = ''open'''),
       sift_helpers.f2_same('SELECT doc->>''kind'', count(*) FROM events WHERE tenant_id BETWEEN 10 AND 20 GROUP BY 1');
DROP INDEX events_ser_idx;

-- Parallel in-RAM ranged staging
SET min_parallel_table_scan_size = 0;
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '6MB';
SET temp_file_limit = '0';
CREATE INDEX events_par_idx ON events USING sift_col (tenant_id, event_date, value_num, doc)
	WITH (key_order = 'tenant_id, event_date',
	      paths = 'doc.status text, doc.kind text, doc.val int, doc.items[]{type text}');

SELECT ambuild_temp_bytes = 0 AS par_zero_bytes,
       ambuild_temp_files = 0 AS par_zero_files,
       stage_evictions = 0 AS par_zero_evictions,
       buf_file_seeks = 0 AS par_zero_seeks,
       spilled_slices = 0 AS par_zero_spilled,
       partitions >= 2 AS par_multi_part,
       parts_written <= 2 * partitions AS par_bounded_parts,
       workers_launched > 0 AS par_used_workers,
       stage_chunks_encoded > 0 AND stage_chunks_encoded = stage_chunks_decoded AS par_chunks_matched
FROM sift._test_build_stats();
SELECT * FROM layout_check('events_par_idx', 40000);
SELECT count(*) = 0 AS par_check_clean FROM sift.check('events_par_idx', true);
SELECT sift._test_f2_check_keys('events_par_idx') ~ ' exact$' AS par_keys_exact;
DROP TABLE events;

-- 1b. Tight-budget overflow spill forcing evictions + multi-pass k > fanin reduction with bounded BufFileSeek count.
RESET temp_file_limit;
CREATE TABLE events_spill (
	id bigint,
	tenant_id int,
	val bigint,
	label text,
	code text
) WITH (autovacuum_enabled = false, parallel_workers = 2);

INSERT INTO events_spill
SELECT i,
       (i * 773) % 200 + 1,
       hashint8(i),
       md5(i::text) || md5((i * 7)::text) || md5((i * 13)::text) || md5((i * 19)::text),
       'c-' || (i % 50)
FROM generate_series(1, 25000) i;
VACUUM (FREEZE, ANALYZE) events_spill;

-- 1b-1. Eviction transition: setting temp_file_limit just below 1.25 * est_comp_bytes keeps direct_spill = false
-- so staging starts in RAM (peak_stage_bytes > 0) and then invokes evict_largest_partition() (stage_evictions > 0).
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '1MB';
SET temp_file_limit = '2000kB';
CREATE INDEX events_evict_idx ON events_spill USING sift_col (tenant_id, val, label, code)
	WITH (key_order = 'tenant_id, val');
RESET temp_file_limit;

SELECT spilled_slices > 0 AS evict_did_spill,
       stage_evictions > 0 AS had_evictions,
       peak_stage_bytes > 0 AS had_ram_stage,
       buf_file_seeks <= 3 * stage_chunks_decoded AS evict_bounded_seeks,
       stage_chunks_encoded > 0 AND stage_chunks_decoded >= stage_chunks_encoded AS evict_chunks_ok
FROM sift._test_build_stats();
SELECT count(*) = 0 AS evict_check_clean FROM sift.check('events_evict_idx', true);
DROP INDEX events_evict_idx;

-- 1b-2. Tight-budget parallel overflow spill forcing multi-pass k > fanin reduction with bounded BufFileSeek count.
SET sift.test_limits = 'f2_granule_rows=1024,par_range_granules=1';
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '512kB';
CREATE INDEX events_spill_idx ON events_spill USING sift_col (tenant_id, val, label, code)
	WITH (key_order = 'tenant_id, val');

SELECT spilled_slices > 0 AS did_spill,
       reduce_passes >= 1 AS had_reduce_passes,
       ambuild_temp_files <= 2 * (workers_launched + 1 + partitions) AS bounded_temp_files,
       ambuild_temp_bytes <= (pg_relation_size('events_spill_idx') * 135) / 100 AS bounded_temp_bytes,
       buf_file_seeks <= 5 * stage_chunks_decoded AS bounded_seeks,
       stage_chunks_encoded > 0 AND stage_chunks_decoded >= stage_chunks_encoded AS chunks_decoded_ok
FROM sift._test_build_stats();
SELECT count(*) = 0 AS spill_check_clean FROM sift.check('events_spill_idx', true);
SELECT sift._test_f2_check_keys('events_spill_idx') ~ ' exact$' AS spill_keys_exact;
SELECT sift_helpers.f2_same('SELECT id, code FROM events_spill WHERE tenant_id = 17 ORDER BY val LIMIT 10');
DROP TABLE events_spill;
SET sift.test_limits = 'par_range_granules=1';

-- 1c. Monotonic pre-ordered table (idx_bytes > mwm fast path: zero spill, zero staged chunks).
CREATE TABLE events_mono (
	tenant_id int,
	event_date date,
	id bigint,
	label text
) WITH (autovacuum_enabled = false);

INSERT INTO events_mono
SELECT (i - 1) / 100 + 1,
       date '2025-01-01' + ((i - 1) % 100),
       i,
       md5(i::text) || md5((i + 1)::text)
FROM generate_series(1, 20000) i;
VACUUM (FREEZE, ANALYZE) events_mono;

SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '512kB';
CREATE INDEX events_mono_idx ON events_mono USING sift_col (tenant_id, event_date, id, label)
	WITH (key_order = 'tenant_id, event_date');

SELECT pg_relation_size('events_mono_idx') > 512 * 1024 AS idx_exceeds_mwm,
       sample_monotonic AS detected_monotonic,
       ambuild_temp_bytes = 0 AS mono_zero_temp,
       stage_chunks_encoded = 0 AS mono_zero_staged,
       buf_file_seeks = 0 AS mono_zero_seeks,
       partitions = 1 AS mono_single_part
FROM sift._test_build_stats();
SELECT count(*) = 0 AS mono_check_clean FROM sift.check('events_mono_idx', true);
SELECT sift._test_f2_check_keys('events_mono_idx') ~ ' exact$' AS mono_keys_exact;
DROP TABLE events_mono;

-- 1d. Heavy Zipf hot-key skew (35% of rows on tenant_id = 1).
CREATE TABLE events_skew (
	id bigint,
	tenant_id int,
	event_date date,
	value_num float8,
	label text
) WITH (autovacuum_enabled = false, parallel_workers = 2);

INSERT INTO events_skew
SELECT i,
       CASE WHEN i % 20 < 7 THEN 1 ELSE 2 + ((i * 7919) % 500) END,
       date '2025-01-01' + (i % 120),
       (i % 500) / 10.0,
       md5(i::text)
FROM generate_series(1, 25000) i;
VACUUM (FREEZE, ANALYZE) events_skew;

SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '1MB';
CREATE INDEX events_skew_idx ON events_skew USING sift_col (tenant_id, event_date, value_num, label)
	WITH (key_order = 'tenant_id, event_date');

SELECT parts_written > 0 AS skew_wrote_parts,
       workers_launched > 0 AS skew_used_workers
FROM sift._test_build_stats();
SELECT sift._test_f2_check_keys('events_skew_idx') ~ ' exact$' AS skew_keys_exact;
SELECT count(*) = 0 AS skew_check_clean FROM sift.check('events_skew_idx', true);
SELECT sift_helpers.f2_same('SELECT count(*), sum(value_num) FROM events_skew WHERE tenant_id = 1') AS hot_key_same,
       sift_helpers.f2_same('SELECT count(*), sum(value_num) FROM events_skew WHERE tenant_id = 450') AS tail_key_same;
DROP TABLE events_skew;

DROP FUNCTION layout_check(regclass, bigint);
RESET maintenance_work_mem;
RESET min_parallel_table_scan_size;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET temp_file_limit;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET client_min_messages;
RESET jit;
DROP EXTENSION pg_sift_helpers, pg_sift_test, pg_sift;
