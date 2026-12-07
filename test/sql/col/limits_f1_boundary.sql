-- Boundary tests for Format 1 sift_col limits (preagg, shred, dict, sets, layout, gord, stats)
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
\set VERBOSITY terse

-- Format 2 f2_leaves boundary (at_limit vs over_limit)
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_leaves=4';
CREATE TABLE col_f2_leaf_tbl (a int, b int, c int, d int, e int);
CREATE INDEX col_f2_leaf_ok ON col_f2_leaf_tbl USING sift_col (a, b, c, d);
CREATE INDEX col_f2_leaf_bad ON col_f2_leaf_tbl USING sift_col (a, b, c, d, e);
DROP TABLE col_f2_leaf_tbl;
RESET sift.test_limits;

-- Format 1 option, schema, preagg, set, shred, dict boundaries
SET sift.test_create_format1 = on;
SET max_parallel_maintenance_workers = 0;

-- cube_dims, cube_measures, super_fan_max, int_digits, wide_digits
SET sift.test_limits = 'cube_dims=2,cube_measures=1,super_fan_max=4';
CREATE TABLE col_pagg_opts (d1 int, d2 int, d3 int, m1 int, m2 int);
INSERT INTO col_pagg_opts SELECT i % 3, i % 4, i % 5, i, i * 2 FROM generate_series(1, 20) i;
CREATE INDEX col_pagg_ok ON col_pagg_opts USING sift_col (d1, d2, d3, m1, m2)
	WITH (preagg = 'cube(d1: m1; d2)', superunit = 4);
CREATE INDEX col_pagg_bad_dims ON col_pagg_opts USING sift_col (d1, d2, d3, m1, m2)
	WITH (preagg = 'cube(d1: m1; d2; d3)', superunit = 0);
CREATE INDEX col_pagg_bad_meas ON col_pagg_opts USING sift_col (d1, d2, d3, m1, m2)
	WITH (preagg = 'cube(d1: m1, m2)', superunit = 0);
CREATE INDEX col_pagg_bad_super ON col_pagg_opts USING sift_col (d1, d2, d3, m1, m2)
	WITH (superunit = 5);
DROP INDEX col_pagg_ok;
RESET sift.test_limits;

-- cube_groups, calendar_groups, explicit_groups, rollup_tuples, set_keys_max, presence_pct, lst_share_div
SET sift.test_limits = 'cube_groups=3,calendar_groups=3,explicit_groups=3,rollup_tuples=3,set_keys_max=3,presence_pct=1,lst_share_div=2,int_digits=4,unit_rows=10';
CREATE TABLE col_f1_vals (id int, grp int, dt date, amt numeric(5,2), sm numeric(4,2), tag text);
INSERT INTO col_f1_vals
SELECT i, i % 5, date '2025-01-01' + (i % 5), (i % 100)::numeric / 10, (i % 10)::numeric / 10, 't' || (i % 5)
FROM generate_series(1, 40) i;
CREATE INDEX col_f1_vals_idx ON col_f1_vals USING sift_col (id, grp, dt, amt, sm, tag)
	WITH (preagg = 'cube(grp: sm)', rollup_columns = 'grp, dt: sm', key_columns = 'grp, tag');
ANALYZE col_f1_vals;

SELECT grp, count(*), sum(amt), sum(sm) FROM col_f1_vals GROUP BY grp ORDER BY grp;
SET sift.enable_agg = off;
SELECT grp, count(*), sum(amt), sum(sm) FROM col_f1_vals GROUP BY grp ORDER BY grp;
RESET sift.enable_agg;
SELECT count(DISTINCT grp) FROM col_f1_vals;
DROP TABLE col_f1_vals, col_pagg_opts;
RESET sift.test_limits;

-- shred_spec_bytes, shred_leaves, shred_groups, shred_steps, shred_text, key_store_codes
CREATE TABLE col_shred_lim (id int, doc jsonb);
INSERT INTO col_shred_lim VALUES
	(1, '{"a":{"b":"short"},"arr":[{"k":"12345678"}]}'),
	(2, '{"a":{"b":"longervalue"},"arr":[{"k":"1234567890"}]}');

SET sift.test_limits = 'shred_leaves=2,shred_groups=2,shred_steps=4,shred_spec_bytes=80,shred_text=8';
CREATE INDEX col_shred_ok ON col_shred_lim USING sift_col (id, doc)
	WITH (paths = 'doc.a.b text, doc.arr[].k text');
CREATE INDEX col_shred_bad_leaves ON col_shred_lim USING sift_col (id, doc)
	WITH (paths = 'doc.a.b text, doc.arr[].k text, doc.c int');
CREATE INDEX col_shred_bad_groups ON col_shred_lim USING sift_col (id, doc)
	WITH (paths = 'doc.arr[].k text, doc.other[].v int');
CREATE INDEX col_shred_bad_steps ON col_shred_lim USING sift_col (id, doc)
	WITH (paths = 'doc.a.b.c.d text');
CREATE INDEX col_shred_bad_bytes ON col_shred_lim USING sift_col (id, doc)
	WITH (paths = 'doc.a.b text, doc.very_long_field_name_exceeding_spec_bytes_limit_exceeded_now text');
SELECT count(*), min(doc->'a'->>'b') FROM col_shred_lim WHERE (doc->'a'->>'b') IS NOT NULL;
DROP INDEX col_shred_ok;
RESET sift.test_limits;
DROP TABLE col_shred_lim;

-- gord_pos_gap, gord_mem_rows, layout_leaves
SET sift.test_limits = 'gord_pos_gap=2,gord_mem_rows=5,layout_leaves=2';
CREATE TABLE col_gord_lim (a int, b int, c int);
INSERT INTO col_gord_lim SELECT i, i % 3, i * 10 FROM generate_series(1, 20) i;
CREATE INDEX col_gord_lim_idx ON col_gord_lim USING sift_col (a, b, c) WITH (key_order = 'b, a');
SELECT a FROM col_gord_lim WHERE b = 1 ORDER BY a LIMIT 4;
SELECT a, c FROM col_gord_lim ORDER BY a LIMIT 4;
RESET sift.test_limits;
DROP TABLE col_gord_lim;

-- par_build_workers, merge_fanin, arena_slots, key_store_codes (at_limit passes, over_limit errors)
SET max_parallel_maintenance_workers = 2;
SET min_parallel_table_scan_size = 0;
SELECT sift._test_arena_slots(1);
SET sift.test_limits = 'par_build_workers=1,merge_fanin=2,arena_slots=1,key_store_codes=3,write_buffer_kb=64';
CREATE TABLE col_ks_mem (entity_id int NOT NULL, k text NOT NULL);
INSERT INTO col_ks_mem SELECT g, 'k' || (g % 3) FROM generate_series(1, 30) g;
CREATE UNIQUE INDEX col_ks_mem_u ON col_ks_mem (k, entity_id);
CREATE TABLE col_ks_lim (id int, entity_id int, s text) WITH (parallel_workers = 2);
INSERT INTO col_ks_lim SELECT g, 1 + (g % 30), repeat('x', 500) FROM generate_series(1, 300) g;
CREATE INDEX col_ks_idx ON col_ks_lim USING sift_col (id, entity_id, s)
	WITH (scope = 'k: entity_id -> col_ks_mem(entity_id, k)', write_buffer_limit = 64);
CREATE TABLE col_ks_lim2 (id int, s text);
INSERT INTO col_ks_lim2 SELECT g, repeat('a', 500) FROM generate_series(1, 200) g;
CREATE INDEX col_ks_idx2 ON col_ks_lim2 USING sift_col (id, s) WITH (write_buffer_limit = 64);
INSERT INTO col_ks_lim SELECT g, 1 + (g % 30), repeat('y', 500) FROM generate_series(301, 500) g;
SELECT sift.promote('col_ks_idx') >= 1 AS promoted_1;
INSERT INTO col_ks_lim SELECT g, 1 + (g % 30), repeat('z', 500) FROM generate_series(501, 700) g;
SELECT sift.promote('col_ks_idx') >= 1 AS promoted_2;
INSERT INTO col_ks_lim SELECT g, 1 + (g % 30), repeat('w', 500) FROM generate_series(701, 900) g;
SELECT sift.promote('col_ks_idx') >= 1 AS promoted_3;
SELECT sift.merge('col_ks_idx', true) >= 1 AS merged_fanin;
INSERT INTO col_ks_lim2 VALUES (201, 'tail');
SELECT count(*) FROM col_ks_lim2;
INSERT INTO col_ks_mem VALUES (31, 'k3');
INSERT INTO col_ks_lim VALUES (901, 31, 'over');
SELECT sift.promote('col_ks_idx');
RESET sift.test_limits;
SELECT sift._test_arena_slots(256);
RESET min_parallel_table_scan_size;
RESET max_parallel_maintenance_workers;
DROP TABLE col_ks_lim2, col_ks_lim, col_ks_mem;

RESET sift.test_create_format1;
DROP EXTENSION pg_sift_test;
