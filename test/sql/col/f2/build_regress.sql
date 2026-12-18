-- Track F1 build pipeline, staging & bulk extents regressions (P0-1..P0-5, P1-1..P1-4).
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

CREATE FUNCTION zcensus(index regclass, leaf text, op int, c float8[]) RETURNS text
	LANGUAGE C AS 'pg_sift', 'sift_test_f2_zone_census';

-- T-P0-1: Wide multi-element JSONB map + array table with preagg & small f2_granule_rows
-- forcing ngranules > pa_cap (plus CIC with scope and max_parallel_maintenance_workers = 4).
CREATE TABLE entity_groups (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id))
	WITH (autovacuum_enabled = false);
INSERT INTO entity_groups
SELECT e, 1 + (e * 17) % 12 FROM generate_series(1, 200) e;

CREATE TABLE wide_facts (
	id bigint,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	metric float8,
	doc jsonb
) WITH (autovacuum_enabled = false, parallel_workers = 4);

INSERT INTO wide_facts
SELECT i,
       (i * 773) % 200 + 1,
       date '2025-01-01' + ((i * 31) % 60),
       (i % 100)::float8,
       jsonb_build_object(
           'metrics', jsonb_build_object('m1', (i % 10)::float8, 'm2', ((i % 7) + 0.5)::float8),
           'items', (SELECT jsonb_agg(jsonb_build_object('kind', 'k' || (j % 4))) FROM generate_series(1, 8) j),
           'analysis', jsonb_build_object(
               'tags', (SELECT jsonb_agg(jsonb_build_object(
                   'cat', 'c' || (j % 3),
                   'sub', 's' || (j % 4),
                   'pol', CASE WHEN j % 2 = 0 THEN 'pos' ELSE 'neg' END,
                   'score', ((i + j) % 5)::float8
               )) FROM generate_series(1, 14) j)
           )
       )
FROM generate_series(1, 2000) i;
VACUUM (FREEZE, ANALYZE) wide_facts, entity_groups;

SET sift.test_limits = 'f2_granule_rows=32,par_range_granules=1';
SET maintenance_work_mem = '512kB';
SET min_parallel_table_scan_size = 0;
SET max_parallel_maintenance_workers = 4;

CREATE INDEX CONCURRENTLY wide_facts_idx ON wide_facts USING sift_col (entity_id, event_date, metric, doc)
	WITH (key_order = 'entity_id, event_date',
	      paths = 'doc.metrics.* float8, doc.items[]{kind text}, doc.analysis.tags[]{cat text, sub text, pol text, score float8}',
	      scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');

SELECT partitions >= 2 AS p01_partitioned,
       stage_chunks_encoded > 0 AS p01_staged
FROM sift._test_build_stats();
SELECT sum(d.nrows) = 2000 AS p01_all_rows,
       count(*) >= 2 AS p01_parts_built
FROM sift._test_f2_partitions('wide_facts_idx') p,
     LATERAL sift._test_f2_parts('wide_facts_idx', p.part_id, p.key_lo) d;
SELECT count(*) = 0 AS p01_check_clean FROM sift.check('wide_facts_idx', true);
SELECT sift_helpers.f2_same('SELECT entity_id, count(*), sum(metric) FROM wide_facts WHERE entity_id <= 20 GROUP BY 1 ORDER BY 1') AS p01_scalar_parity,
       sift_helpers.f2_same('SELECT m.key, count(*), sum(m.value::float8) FROM wide_facts, jsonb_each_text(doc->''metrics'') m GROUP BY 1 ORDER BY 1') AS p01_map_parity,
       sift_helpers.f2_same('SELECT e->>''cat'', count(*), sum((e->>''score'')::float8) FROM wide_facts, jsonb_array_elements(doc->''analysis''->''tags'') e GROUP BY 1 ORDER BY 1') AS p01_array_parity;

DROP TABLE wide_facts, entity_groups;
SET sift.test_limits = 'par_range_granules=1';

-- T-P0-2: >= 3-pass reduce with take == 1 carry-over from pass 0 through pass 1 into pass 2.
-- 4368 rows in grp = 1 (each 132KB -> 1 row per flush at work_cap = 128KB) produce 4368 slices in
-- partition 0: pass 0 (fanin=16) -> 273 slices in reduce_files[0]; pass 1 -> 17 slices in
-- reduce_files[1] + 1 carry-over slice (still in reduce_files[0]); pass 2 merges slices into
-- reduce_files[0] while reading the carry-over slice from reduce_files[0].
CREATE TABLE reduce_carry (id int, grp int, pad text) WITH (autovacuum_enabled = false);
WITH blobs AS (SELECT repeat('a', 132000) AS sa, 'b'::text AS sb)
INSERT INTO reduce_carry
SELECT k, CASE WHEN k <= 4368 THEN 1 ELSE 2 END, CASE WHEN k <= 4368 THEN blobs.sa ELSE blobs.sb END
FROM blobs, (SELECT 1 + ((i * 7919) % 8768) AS k FROM generate_series(0, 8767) i) s;
VACUUM (FREEZE, ANALYZE) reduce_carry;

SET maintenance_work_mem = '128kB';
SET max_parallel_maintenance_workers = 0;
CREATE INDEX reduce_carry_idx ON reduce_carry USING sift_col (grp, id, pad) WITH (key_order = 'grp, id');

SELECT partitions >= 2 AS p02_partitioned,
       reduce_passes >= 3 AS p02_three_passes
FROM sift._test_build_stats();
SELECT count(*) = 0 AS p02_check_clean FROM sift.check('reduce_carry_idx', true);
SELECT sift._test_f2_check_keys('reduce_carry_idx') ~ 'rows=8768 exact$' AS p02_keys_exact;
SELECT sift_helpers.f2_same('SELECT grp, count(*), sum(id::bigint), min(id), max(id) FROM reduce_carry GROUP BY 1 ORDER BY 1') AS p02_parity;
DROP TABLE reduce_carry;

-- T-P0-3: High fan-out constant/mostly-null JSONB array (45 elems/row) + xpay + staged deletes under spill.
CREATE TABLE arr_overflow (id int, grp int, doc jsonb) WITH (autovacuum_enabled = false);
WITH elem AS (
	SELECT (SELECT jsonb_agg(jsonb_build_object('a', '', 'b', CASE WHEN j % 20 = 0 THEN 'v' ELSE NULL END, 'c', '', 'd', ''))
	        FROM generate_series(1, 45) j) AS arr
)
INSERT INTO arr_overflow
SELECT i, (i * 773) % 10 + 1,
       jsonb_build_object(
           'arr', elem.arr,
           'val', CASE WHEN i % 20 = 0 THEN to_jsonb('bad_int'::text) ELSE to_jsonb(i % 100) END
       )
FROM elem, generate_series(1, 1200) i;
VACUUM ANALYZE arr_overflow;

SET maintenance_work_mem = '256kB';
SET max_parallel_maintenance_workers = 0;
BEGIN;
DELETE FROM arr_overflow WHERE id % 10 = 0;
CREATE INDEX arr_overflow_idx ON arr_overflow USING sift_col (grp, id, doc)
	WITH (key_order = 'grp, id', paths = 'doc.arr[]{a text, b text, c text, d text}, doc.val int');
COMMIT;

SELECT partitions >= 2 AS p03_partitioned,
       stage_chunks_decoded > 0 AS p03_decoded
FROM sift._test_build_stats();
SELECT count(*) = 0 AS p03_check_clean FROM sift.check('arr_overflow_idx', true);
SELECT sift_helpers.f2_same('SELECT grp, count(*), sum(id) FROM arr_overflow GROUP BY 1 ORDER BY 1') AS p03_row_parity,
       sift_helpers.f2_same('SELECT count(*), count(e->>''b'') FROM arr_overflow, jsonb_array_elements(doc->''arr'') e') AS p03_elem_parity;
DROP TABLE arr_overflow;

-- T-P0-5: float8 sort key with NaN, -Infinity, Infinity, -0.0, 0.0, NULL (multi-granule ORDER BY & range parity).
SET sift.test_limits = 'f2_granule_rows=32,par_range_granules=1';
CREATE TABLE f8_nan_tbl (id int, score float8) USING sift_table;
SELECT sift.table_set_option('f8_nan_tbl', 'key_order', 'score') IS NOT NULL AS p05_ko_set;
INSERT INTO f8_nan_tbl
SELECT i,
       CASE i % 7
           WHEN 0 THEN 'NaN'::float8
           WHEN 1 THEN '-Infinity'::float8
           WHEN 2 THEN 'Infinity'::float8
           WHEN 3 THEN '-0.0'::float8
           WHEN 4 THEN '0.0'::float8
           WHEN 5 THEN NULL::float8
           ELSE ((i * 97) % 200 - 100)::float8 / 10.0
       END
FROM generate_series(1, 300) i;
VACUUM f8_nan_tbl;

SELECT count(*) = 0 AS p05_strict_order
FROM (SELECT score, lag(score) OVER () AS prev FROM f8_nan_tbl) s
WHERE prev IS NOT NULL AND score IS NOT NULL AND score < prev;
SELECT count(*) = 0 AS p05_check_clean FROM sift.check('f8_nan_tbl', true);
SELECT sift_helpers.f2_same('SELECT count(*) FROM f8_nan_tbl WHERE score > 0') AS p05_gt_parity,
       sift_helpers.f2_same('SELECT count(*) FROM f8_nan_tbl WHERE score = ''NaN''::float8') AS p05_nan_parity,
       sift_helpers.f2_same('SELECT score, count(*) FROM f8_nan_tbl GROUP BY 1 ORDER BY 1') AS p05_order_parity;
DROP TABLE f8_nan_tbl;
SET sift.test_limits = 'par_range_granules=1';

-- T-P1-1: Parallel CREATE INDEX & CIC keep atomic bulk-extent path active (low shared-buffer extends).
CREATE TABLE bulk_facts (id bigint, grp int, pad text) WITH (autovacuum_enabled = false, parallel_workers = 2);
INSERT INTO bulk_facts
SELECT i, (i * 773) % 100 + 1,
       md5(i::text) || md5((i * 3)::text) || md5((i * 7)::text) || md5((i * 11)::text) || md5((i * 13)::text) || md5((i * 17)::text) ||
       md5((i * 19)::text) || md5((i * 23)::text) || md5((i * 29)::text) || md5((i * 31)::text) || md5((i * 37)::text) || md5((i * 41)::text)
FROM generate_series(1, 6000) i;
VACUUM (FREEZE, ANALYZE) bulk_facts;

SET maintenance_work_mem = '512kB';
SET min_parallel_table_scan_size = 0;

-- CIC streaming build (> 512KB per part): atomic bulk extents keep shared-buffer extended bytes < 25% of index size
-- while data pages still go through shared buffers (portable across PG17 op_bytes and PG18+ extend_bytes).
SET max_parallel_maintenance_workers = 0;
SELECT pg_stat_reset_shared('io') IS NOT NULL AS p11_reset_cic;
CREATE INDEX CONCURRENTLY bulk_facts_cic ON bulk_facts USING sift_col (grp, id, pad) WITH (key_order = 'grp, id');
SELECT pg_stat_force_next_flush() IS NOT NULL AS p11_flush_cic;
SELECT coalesce(sum(coalesce((to_jsonb(io)->>'extend_bytes')::bigint,
                             io.extends * coalesce((to_jsonb(io)->>'op_bytes')::bigint, 8192))), 0)
       < pg_relation_size('bulk_facts_cic') / 4 AS p11_cic_used_bulk_extents
FROM pg_stat_io io WHERE io.object = 'relation' AND io.context = 'normal';
SELECT count(*) = 0 AS p11_cic_clean FROM sift.check('bulk_facts_cic', true);
DROP INDEX bulk_facts_cic;

-- Parallel CREATE INDEX streaming build
SET sift.test_limits = 'f2_granule_rows=512,par_range_granules=1';
SET max_parallel_maintenance_workers = 2;
SELECT pg_stat_reset_shared('io') IS NOT NULL AS p11_reset_par;
CREATE INDEX bulk_facts_par ON bulk_facts USING sift_col (grp, id, pad) WITH (key_order = 'grp, id');
SELECT workers_launched > 0 AS p11_par_workers, partitions >= 2 AS p11_par_parts FROM sift._test_build_stats();
SELECT pg_stat_force_next_flush() IS NOT NULL AS p11_flush_par;
SELECT coalesce(sum(coalesce((to_jsonb(io)->>'extend_bytes')::bigint,
                             io.extends * coalesce((to_jsonb(io)->>'op_bytes')::bigint, 8192))), 0)
       < pg_relation_size('bulk_facts_par') / 4 AS p11_par_used_bulk_extents
FROM pg_stat_io io WHERE io.object = 'relation' AND io.context = 'normal';
SELECT count(*) = 0 AS p11_par_clean FROM sift.check('bulk_facts_par', true);
DROP INDEX bulk_facts_par;
SET sift.test_limits = 'par_range_granules=1';

-- T-P1-4: Mid-build error (ENOSPC) during CIC streaming build releases allocated extents back to FSM.
SET max_parallel_maintenance_workers = 0;
SET sift.test_disk_blocks = 200;
\set ON_ERROR_STOP 0
CREATE INDEX CONCURRENTLY bulk_facts_enospc ON bulk_facts USING sift_col (grp, id, pad) WITH (key_order = 'grp, id');
\set ON_ERROR_STOP 1
RESET sift.test_disk_blocks;
SELECT sift._test_f2_fsm('bulk_facts_enospc') !~ 'c0=0 c1=0 c2=0 c3=0 c4=0 c5=0 c6=0 c7=0 c8=0 c9=0 c10=0 queue=0/0' AS p14_extents_released;
DROP INDEX bulk_facts_enospc;
DROP TABLE bulk_facts;

-- T-P1-2: Freshly streamed parts set SIFT_ZONE_ALL_INT_EXACT and SIFT_ZONE_KEY_EXACT.
CREATE TABLE zone_facts (id bigint, grp int, fval float8, doc jsonb, pad text) WITH (autovacuum_enabled = false);
INSERT INTO zone_facts
SELECT i, (i * 773) % 100 + 1, (i % 50)::float8,
       CASE WHEN ((i * 773) % 100 + 1) <= 40 THEN jsonb_build_object('flag', 'yes') ELSE '{}'::jsonb END,
       repeat(md5(i::text), 8)
FROM generate_series(1, 3000) i;
VACUUM (FREEZE, ANALYZE) zone_facts;

SET maintenance_work_mem = '256kB';
SET max_parallel_maintenance_workers = 0;
CREATE INDEX zone_facts_idx ON zone_facts USING sift_col (grp, id, fval, doc sift.col_jsonb_ops, pad)
	WITH (key_order = 'grp, id', paths = 'doc.flag text');

SELECT partitions >= 2 AS p12_partitioned, stage_chunks_encoded > 0 AS p12_streamed FROM sift._test_build_stats();
SELECT zcensus('zone_facts_idx', 'fval', 1, ARRAY[1.5]::float8[]) ~ '^[1-9][0-9]*/0/0$' AS p12_all_int_exact;
SET enable_seqscan = off; SET enable_indexscan = off; SET enable_bitmapscan = on; SET sift.enable_agg = off;
SELECT sift._test_f2_scan_counters(true) IS NOT NULL AS p12_prune_reset;
SELECT count(*) = 1200 AS p12_key_exists_cnt FROM zone_facts WHERE doc ? 'flag';
SELECT (sift._test_f2_scan_counters(true))[3] > 0 AS p12_key_exact_pruned;
RESET enable_seqscan; RESET enable_indexscan; RESET enable_bitmapscan; RESET sift.enable_agg;
DROP TABLE zone_facts;

-- T-P1-3: Freshly streamed parts honor time_slice (per-epoch split + HOT/COLD flags + pruning).
CREATE TABLE ts_facts (id bigint, entity_id int, event_date date, pad text) WITH (autovacuum_enabled = false);
INSERT INTO ts_facts
SELECT i, (i * 773) % 100 + 1,
       CASE i % 4
           WHEN 0 THEN date '2024-11-01' + (i % 20)
           WHEN 1 THEN date '2024-12-01' + (i % 20)
           WHEN 2 THEN date '2025-01-01' + (i % 20)
           ELSE date_trunc('month', current_date)::date + (i % 10)
       END,
       repeat(md5(i::text), 8)
FROM generate_series(1, 3000) i;
VACUUM (FREEZE, ANALYZE) ts_facts;

SET maintenance_work_mem = '256kB';
SET max_parallel_maintenance_workers = 0;
CREATE INDEX ts_facts_idx ON ts_facts USING sift_col (entity_id, event_date, id, pad)
	WITH (key_order = 'entity_id, event_date', time_slice = '1 month');

SELECT partitions >= 2 AS p13_partitioned, stage_chunks_encoded > 0 AS p13_streamed FROM sift._test_build_stats();
SELECT bool_and(nparts = 4 AND hot = 1 AND cold = 3) AS p13_epochs_tagged
FROM (
	SELECT p.part_id, count(*) AS nparts,
	       count(*) FILTER (WHERE (d.flags & 32) <> 0) AS hot,
	       count(*) FILTER (WHERE (d.flags & 64) <> 0) AS cold
	FROM sift._test_f2_partitions('ts_facts_idx') p,
	     LATERAL sift._test_f2_parts('ts_facts_idx', p.part_id, p.key_lo) d
	GROUP BY p.part_id
) s;
SELECT count(*) = 0 AS p13_check_clean FROM sift.check('ts_facts_idx', true);
SELECT sift_helpers.f2_same('SELECT date_trunc(''month'', event_date), count(*) FROM ts_facts GROUP BY 1 ORDER BY 1') AS p13_parity;
DROP TABLE ts_facts;

DROP FUNCTION zcensus(regclass, text, int, float8[]);
RESET maintenance_work_mem;
RESET min_parallel_table_scan_size;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET client_min_messages;
RESET jit;
DROP EXTENSION pg_sift_helpers, pg_sift_test, pg_sift;
