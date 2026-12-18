\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
-- small tables that still split into several key ranges in a parallel build
SET sift.test_limits = 'par_range_granules=1';
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION disjoint_parts(idx regclass, expected_rows bigint)
RETURNS TABLE(partitioned bool, disjoint bool, all_rows bool) LANGUAGE sql AS $$
	WITH ranges AS (
		SELECT min(d.key_lo) AS lo,
		       lag(max(d.key_hi)) OVER (ORDER BY p.key_lo NULLS FIRST) AS prev_hi,
		       sum(d.nrows) AS nrows
		FROM sift._test_f2_partitions(idx) p,
		     LATERAL sift._test_f2_parts(idx, p.part_id, p.key_lo) d
		GROUP BY p.part_id, p.key_lo
	)
	SELECT count(*) >= 2, bool_and(prev_hi < lo), sum(nrows) = expected_rows FROM ranges
$$;

-- 1. Wide JSONB (~1.5 KB/row) with narrow paths + key_order:
--    shredded size exceeds working budget (forces partitioned staging),
--    while compressed slices fit in RAM with 0 temp files under temp_file_limit = '0'.
CREATE TABLE events_wide (
	id bigint,
	tenant_id int,
	created_at timestamp,
	doc jsonb
) WITH (parallel_workers = 2);
INSERT INTO events_wide
SELECT i,
       (i * 773) % 400 + 1,
       timestamp '2025-01-01' + ((i * 97) % 100000) * interval '1 second',
       jsonb_build_object(
           'status', (ARRAY['new', 'open', 'closed', 'paused'])[1 + i % 4],
           'kind', 'k-' || (i % 25),
           'amount', (i % 5000) / 10.0,
           'items', jsonb_build_array(
               jsonb_build_object('type', 't-' || (i % 7)),
               jsonb_build_object('type', 't-' || ((i + 1) % 7))
           ),
           'blob', repeat(md5(i::text), 40)
       )
FROM generate_series(1, 40000) i;
VACUUM (FREEZE, ANALYZE) events_wide;

-- 1a. Serial in-RAM partitioned staging with temp_file_limit = '0'
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '4MB';
SET temp_file_limit = '0';
SELECT pg_stat_force_next_flush();
SELECT temp_files AS tf_before FROM pg_stat_database WHERE datname = current_database() \gset
CREATE INDEX events_wide_ser_idx ON events_wide USING sift_col (tenant_id, created_at, doc)
	WITH (key_order = 'tenant_id, created_at',
	      paths = 'doc.status text, doc.kind text, doc.amount float8, doc.items[]{type text}');
SELECT pg_stat_force_next_flush();
SELECT temp_files - :tf_before = 0 AS zero_pg_temp_files
FROM pg_stat_database WHERE datname = current_database();
SELECT ambuild_temp_bytes = 0 AS zero_bytes, ambuild_temp_files = 0 AS zero_files,
       spilled_slices = 0 AS zero_spilled, partitions >= 2 AS multi_part,
       parts_written >= partitions AS wrote_parts, workers_launched = 0 AS serial_workers,
       peak_stage_bytes > 0 AS staged_in_ram
FROM sift._test_build_stats();
SELECT * FROM disjoint_parts('events_wide_ser_idx', 40000);
SELECT sift._test_f2_check_keys('events_wide_ser_idx') ~ ' exact$' AS keys_exact;
SELECT sift.col_verify('events_wide_ser_idx', true) IS NOT NULL AS verified;
SELECT sift_helpers.f2_same('SELECT id, tenant_id FROM events_wide WHERE tenant_id = 42 AND doc->>''status'' = ''open'''),
       sift_helpers.f2_same('SELECT doc->>''kind'', count(*), sum((doc->>''amount'')::float8) FROM events_wide WHERE tenant_id BETWEEN 10 AND 20 GROUP BY 1');
DROP INDEX events_wide_ser_idx;

-- 1b. Parallel in-RAM partitioned staging with temp_file_limit = '0'
SET min_parallel_table_scan_size = 0;
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '6MB';
SET temp_file_limit = '0';
SELECT pg_stat_force_next_flush();
SELECT temp_files AS tf_before FROM pg_stat_database WHERE datname = current_database() \gset
CREATE INDEX events_wide_par_idx ON events_wide USING sift_col (tenant_id, created_at, doc)
	WITH (key_order = 'tenant_id, created_at',
	      paths = 'doc.status text, doc.kind text, doc.amount float8, doc.items[]{type text}');
SELECT pg_stat_force_next_flush();
SELECT temp_files - :tf_before = 0 AS zero_pg_temp_files
FROM pg_stat_database WHERE datname = current_database();
SELECT ambuild_temp_bytes = 0 AS zero_bytes, ambuild_temp_files = 0 AS zero_files,
       spilled_slices = 0 AS zero_spilled, partitions >= 2 AS multi_part,
       parts_written >= partitions AS wrote_parts, workers_launched > 0 AS used_workers,
       peak_stage_bytes > 0 AS staged_in_ram
FROM sift._test_build_stats();
SELECT * FROM disjoint_parts('events_wide_par_idx', 40000);
SELECT sift._test_f2_check_keys('events_wide_par_idx') ~ ' exact$' AS keys_exact;
SELECT sift.col_verify('events_wide_par_idx', true) IS NOT NULL AS verified;
SELECT sift_helpers.f2_same('SELECT id, tenant_id FROM events_wide WHERE tenant_id = 42 AND doc->>''status'' = ''open'''),
       sift_helpers.f2_same('SELECT count(*) FROM events_wide WHERE doc->''items'' @> ''[{"type": "t-3"}]''');

-- 1c. Parallel CREATE INDEX CONCURRENTLY on wide JSONB with 0 temp files
DROP INDEX events_wide_par_idx;
CREATE INDEX CONCURRENTLY events_wide_cic_idx ON events_wide USING sift_col (tenant_id, created_at, doc)
	WITH (key_order = 'tenant_id, created_at',
	      paths = 'doc.status text, doc.kind text, doc.amount float8, doc.items[]{type text}');
SELECT ambuild_temp_bytes = 0 AS cic_zero_bytes, ambuild_temp_files = 0 AS cic_zero_files,
       spilled_slices = 0 AS cic_zero_spilled, partitions >= 2 AS cic_multi_part,
       workers_launched > 0 AS cic_used_workers
FROM sift._test_build_stats();
SELECT indisvalid FROM pg_index WHERE indexrelid = 'events_wide_cic_idx'::regclass;
SELECT * FROM disjoint_parts('events_wide_cic_idx', 40000);
SELECT sift._test_f2_check_keys('events_wide_cic_idx') ~ ' exact$' AS cic_keys_exact;
SELECT sift.col_verify('events_wide_cic_idx', true) IS NOT NULL AS cic_verified;
DROP TABLE events_wide;

-- 2. Overflow spill-and-merge (tight 1MB budget on compressed slices > 1MB, tiny spill vs raw heap)
RESET temp_file_limit;
CREATE TABLE events_spill (
	id bigint,
	tenant_id int,
	val bigint,
	label text,
	doc jsonb
) WITH (parallel_workers = 2);
INSERT INTO events_spill
SELECT i,
       (i * 773) % 400 + 1,
       hashint8(i),
       md5(i::text) || md5((i * 7)::text) || md5((i * 13)::text),
       jsonb_build_object('status', CASE WHEN i % 3 = 0 THEN 'ok' ELSE 'new' END, 'blob', repeat(md5((i % 200)::text), 40))
FROM generate_series(1, 30000) i;
VACUUM (FREEZE, ANALYZE) events_spill;

-- 2a. Serial overflow spill-and-merge
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '1MB';
CREATE INDEX events_spill_ser_idx ON events_spill USING sift_col (tenant_id, val, label, doc)
	WITH (key_order = 'tenant_id, val', paths = 'doc.status text');
SELECT ambuild_temp_bytes > 0 AS did_spill, ambuild_temp_files > 0 AS had_temp_files,
       spilled_slices > 0 AS had_spilled_slices, partitions >= 2 AS multi_part,
       workers_launched = 0 AS serial_workers,
       ambuild_temp_bytes < pg_relation_size('events_spill') / 2 AS tiny_spill_vs_heap
FROM sift._test_build_stats();
SELECT * FROM disjoint_parts('events_spill_ser_idx', 30000);
SELECT sift._test_f2_check_keys('events_spill_ser_idx') ~ ' exact$' AS keys_exact;
SELECT sift.col_verify('events_spill_ser_idx', true) IS NOT NULL AS verified;
SELECT sift_helpers.f2_same('SELECT id, label FROM events_spill WHERE tenant_id = 17 ORDER BY val LIMIT 5');
DROP INDEX events_spill_ser_idx;

-- 2b. Parallel overflow spill-and-merge
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '1MB';
CREATE INDEX events_spill_par_idx ON events_spill USING sift_col (tenant_id, val, label, doc)
	WITH (key_order = 'tenant_id, val', paths = 'doc.status text');
SELECT ambuild_temp_bytes > 0 AS par_did_spill, ambuild_temp_files > 0 AS par_had_temp_files,
       spilled_slices > 0 AS par_had_spilled_slices, partitions >= 2 AS par_multi_part,
       workers_launched > 0 AS par_used_workers,
       ambuild_temp_bytes < pg_relation_size('events_spill') / 2 AS par_tiny_spill_vs_heap
FROM sift._test_build_stats();
SELECT * FROM disjoint_parts('events_spill_par_idx', 30000);
SELECT sift._test_f2_check_keys('events_spill_par_idx') ~ ' exact$' AS par_keys_exact;
SELECT sift.col_verify('events_spill_par_idx', true) IS NOT NULL AS par_verified;
SELECT sift_helpers.f2_same('SELECT id, label FROM events_spill WHERE tenant_id = 17 ORDER BY val LIMIT 5');
DROP TABLE events_spill;

-- 3. Monotonic input fast path (sorted heap skips range splitting & staging)
CREATE TABLE events_mono (
	tenant_id int,
	created_at timestamp,
	payload text
);
INSERT INTO events_mono
SELECT (i - 1) / 100 + 1,
       timestamp '2025-01-01' + i * interval '1 second',
       repeat(md5((i % 50)::text), 12)
FROM generate_series(1, 20000) i;
VACUUM (FREEZE, ANALYZE) events_mono;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '1MB';
CREATE INDEX events_mono_idx ON events_mono USING sift_col (tenant_id, created_at, payload)
	WITH (key_order = 'tenant_id, created_at');
SELECT partitions = 1 AS mono_single_part, ambuild_temp_bytes = 0 AS mono_zero_bytes,
       ambuild_temp_files = 0 AS mono_zero_files, spilled_slices = 0 AS mono_zero_spilled,
       peak_stage_bytes = 0 AS mono_no_stage
FROM sift._test_build_stats();
SELECT sift._test_f2_check_keys('events_mono_idx') ~ ' exact$' AS mono_keys_exact;
SELECT sift.col_verify('events_mono_idx', true) IS NOT NULL AS mono_verified;
DROP TABLE events_mono;

-- 4. Array-of-objects + exceptions + xpay round-trip through compressed slice staging
CREATE TABLE events_arr (
	id int,
	tenant_id int,
	doc jsonb
);
INSERT INTO events_arr
SELECT i,
       (i * 773) % 200 + 1,
       jsonb_build_object(
           'items',
           CASE i % 5
               WHEN 0 THEN '[]'::jsonb
               WHEN 1 THEN '"not_an_array"'::jsonb
               WHEN 2 THEN jsonb_build_array(jsonb_build_object('type', 123, 'score', 'bad'), jsonb_build_object('type', 'ok', 'score', 2.5))
               ELSE jsonb_build_array(jsonb_build_object('type', 't-' || (i % 4), 'score', i * 0.5))
           END,
           'pad', md5(i::text) || md5((i * 3)::text) || md5((i * 5)::text)
       )
FROM generate_series(1, 15000) i;
VACUUM (FREEZE, ANALYZE) events_arr;
SET maintenance_work_mem = '1MB';
SET max_parallel_maintenance_workers = 0;
CREATE INDEX events_arr_idx ON events_arr USING sift_col (id, tenant_id, doc)
	WITH (key_order = 'tenant_id, id', paths = 'doc.items[]{type text, score float8}');
SELECT partitions >= 2 AS arr_partitioned FROM sift._test_build_stats();
SELECT * FROM disjoint_parts('events_arr_idx', 15000);
SELECT sift._test_f2_check_keys('events_arr_idx') ~ ' exact$' AS arr_keys_exact;
SELECT sift.col_verify('events_arr_idx', true) IS NOT NULL AS arr_verified;
SELECT sift_helpers.f2_same('SELECT id FROM events_arr WHERE doc->''items'' @> ''[{"type": "ok"}]'''),
       sift_helpers.f2_same('SELECT id FROM events_arr WHERE tenant_id = 77');
DROP TABLE events_arr;

-- 5. Time bounds of parts of several granules: a day past the first granule of a part keeps its 1440 rows (aggregate and bitmap paths)
CREATE TABLE events_time (created_at timestamp, id bigint, tenant_id int);
INSERT INTO events_time
SELECT timestamp '2025-01-01' + i * interval '1 minute', i, i / 1000 FROM generate_series(1, 40000) i ORDER BY (i * 7919) % 40000;
VACUUM (FREEZE, ANALYZE) events_time;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '2MB';
CREATE INDEX events_time_idx ON events_time USING sift_col (created_at, id, tenant_id) WITH (key_order = 'tenant_id, created_at');
SELECT bool_or(granules > 1) AS multi_granule_parts FROM sift.parts('events_time_idx');
SET enable_seqscan = off;
SELECT count(*) AS day_rows FROM events_time WHERE created_at >= '2025-01-27' AND created_at < '2025-01-28';
SET sift.enable_agg = off;
SELECT count(*) AS day_rows_bitmap FROM events_time WHERE created_at >= '2025-01-27' AND created_at < '2025-01-28';
RESET sift.enable_agg;
RESET enable_seqscan;
DROP TABLE events_time;

DROP FUNCTION disjoint_parts(regclass, bigint);
RESET maintenance_work_mem;
RESET min_parallel_table_scan_size;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET client_min_messages;
DROP EXTENSION pg_sift_helpers, pg_sift_test, pg_sift;
