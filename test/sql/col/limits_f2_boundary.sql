-- Boundary tests for Format 2.0 sift_col limits (compaction, projections, kll, point_dir, preagg, prefetch, delvec, locate)
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
\set VERBOSITY terse
SET sift.test_create_format1 = off;
SET max_parallel_maintenance_workers = 0;

-- preagg_dims, preagg_meas, preagg_rleaves, kll_cols, kll_k_max, key_order_cols
SET sift.test_limits = 'preagg_dims=2,preagg_meas=1,preagg_rleaves=2,kll_cols=1,kll_k_max=100,key_order_cols=2';
CREATE TABLE col_f2_opts (k1 int, k2 int, k3 int, d1 int, d2 int, d3 int, v1 int, v2 int, arr jsonb);
INSERT INTO col_f2_opts SELECT i % 3, i % 4, i % 5, i % 2, i % 3, i % 4, i, i * 2,
	jsonb_build_object('items', jsonb_build_array(jsonb_build_object('a', i % 3, 'b', i % 4, 'c', i % 5)))
FROM generate_series(1, 30) i;

CREATE INDEX f2_opt_ok ON col_f2_opts USING sift_col (k1, k2, k3, d1, d2, d3, v1, v2)
	WITH (key_order = 'k1, k2', sketches = 'kll(v1(k = 100))', preagg = 'cube(d1: v1; d2)');
CREATE INDEX f2_ko_bad ON col_f2_opts USING sift_col (k1, k2, k3, v1) WITH (key_order = 'k1, k2, k3');
CREATE INDEX f2_kll_k_bad ON col_f2_opts USING sift_col (k1, v1) WITH (sketches = 'kll(v1(k = 101))');
CREATE INDEX f2_kll_cols_bad ON col_f2_opts USING sift_col (k1, v1, v2) WITH (sketches = 'kll(v1(k = 100), v2(k = 100))');
CREATE INDEX f2_pagg_dims_bad ON col_f2_opts USING sift_col (d1, d2, d3, v1) WITH (preagg = 'cube(d1: v1; d2; d3)');
CREATE INDEX f2_pagg_meas_bad ON col_f2_opts USING sift_col (d1, v1, v2) WITH (preagg = 'cube(d1: v1, v2)');
SET sift.test_limits = 'preagg_rleaves=2';
CREATE INDEX f2_pagg_rl_ok ON col_f2_opts USING sift_col (k1, arr, v1)
	WITH (paths = 'arr[].a int, arr[].b int, arr[].c int', preagg = 'rollup(arr[].a, arr[].b: arr[].c)');
CREATE INDEX f2_pagg_rl_bad ON col_f2_opts USING sift_col (k1, arr, v1)
	WITH (paths = 'arr[].a int, arr[].b int, arr[].c int', preagg = 'rollup(arr[].a, arr[].b, arr[].c)');
DROP INDEX f2_pagg_rl_ok;

-- proj_cols, proj_spec_bytes, proj_where_preds, proj_filter_preds, proj_id_max
SET sift.test_limits = 'proj_cols=2,proj_spec_bytes=80,proj_where_preds=1,proj_filter_preds=1';
SELECT sift.create_projection('f2_opt_ok', 'p_ok1', 'GROUP BY d1, d2 MEASURES count(*), sum(v1) FILTER (WHERE k1 = 1) WHERE k2 > 0');
SELECT sift.create_projection('f2_opt_ok', 'p_bad_cols', 'GROUP BY d1 MEASURES count(*), sum(v1), min(v1)');
SELECT sift.create_projection('f2_opt_ok', 'p_bad_where', 'GROUP BY d1 MEASURES count(*) WHERE k1 = 1 AND k2 = 2');
SELECT sift.create_projection('f2_opt_ok', 'p_bad_filt', 'GROUP BY d1 MEASURES sum(v1) FILTER (WHERE k1 = 1 AND k2 = 2)');
SELECT sift.create_projection('f2_opt_ok', 'p_bad_spec', 'GROUP BY d1, d2 MEASURES sum(v1) WHERE k1 + k2 + d1 + d2 + v1 + v2 + 1234567890 > 0');
SET sift.test_limits = 'proj_id_max=2';
SELECT sift.create_projection('f2_opt_ok', 'p_ok2', 'ORDER BY d1');
SELECT sift.create_projection('f2_opt_ok', 'p_over_id', 'ORDER BY d1');
SELECT sift.drop_projection('f2_opt_ok', 'p_ok2');
SELECT sift.drop_projection('f2_opt_ok', 'p_ok1');
DROP INDEX f2_opt_ok;
RESET sift.test_limits;
DROP TABLE col_f2_opts;

-- compact_fanout, compact_l0_fanout, compact_l0_max, compact_l1_max, stage_fanin_cap, granule_bytes_max,
-- dv_array_max, tid_index_max, pf_budget_pages, del_lockfree_retries, point_cols, point_comp, point_values
SET sift.test_limits = 'f2_granule_rows=4,l0_slab_flush_rows=8,compact_fanout=2,compact_l0_fanout=2,compact_l0_max=2,compact_l1_max=2,stage_fanin_cap=2,granule_bytes_max=64,dv_array_max=2,tid_index_max=1,pf_budget_pages=2,del_lockfree_retries=1,point_cols=1,point_comp=1,point_values=2';
CREATE TABLE f2_comp_lim (id int, p int, s text) USING sift_table WITH (autovacuum_enabled = false);
SELECT (sift._test_f2_compact_stats(true)).calls >= 0 AS reset_stats;
INSERT INTO f2_comp_lim SELECT i, i % 3, repeat('x', 20) || i FROM generate_series(1, 24) i;
INSERT INTO f2_comp_lim SELECT i + 100, i % 3, repeat('y', 20) || i FROM generate_series(1, 16) i;
INSERT INTO f2_comp_lim SELECT i + 200, i % 3, repeat('z', 20) || i FROM generate_series(1, 16) i;
DELETE FROM f2_comp_lim WHERE id % 4 = 0;
SELECT NOT busy AS maintained FROM sift.maintain('f2_comp_lim');
VACUUM f2_comp_lim;
SELECT calls >= 1 AS compacted, rows_out > 0 AS wrote_rows, dead_dropped >= 1 AS dropped_dead FROM sift._test_f2_compact_stats(true);
SELECT dead_rows = 0 AS zero_dead FROM sift.status('f2_comp_lim');
SELECT count(*) = 0 AS clean FROM sift.check('f2_comp_lim', true);
SELECT count(*), sum(id) FROM f2_comp_lim WHERE p IN (0, 1);
SELECT count(*), sum(id) FROM f2_comp_lim WHERE p IN (0, 1, 2);
SET sift.enable_scan = off;
SELECT count(*), sum(id) FROM f2_comp_lim WHERE p IN (0, 1);
SELECT count(*), sum(id) FROM f2_comp_lim WHERE p IN (0, 1, 2);
RESET sift.enable_scan;
DROP TABLE f2_comp_lim;

CREATE TABLE f2_col_lim (id int, p int, s text);
INSERT INTO f2_col_lim SELECT i, i % 3, repeat('a', 20) || i FROM generate_series(1, 40) i;
CREATE INDEX f2_col_idx ON f2_col_lim USING sift_col (id, p, s) WITH (key_order = 'p, id');
SELECT count(*) FROM f2_col_lim WHERE p IN (0, 1);
SELECT count(*) FROM f2_col_lim WHERE p IN (0, 1, 2);
DROP TABLE f2_col_lim;
RESET sift.test_limits;

DROP EXTENSION pg_sift_test;
