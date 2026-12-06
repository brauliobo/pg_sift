-- Boundary tests for sift_table Format 1 & Format 2 limits (at_limit vs over_limit)
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
\set VERBOSITY terse

-- tbl_f2_columns: Format 2 table column cap at CREATE TABLE and ALTER TABLE
SET sift.test_create_format1 = off;
SET sift.test_limits = 'tbl_f2_columns=5';
CREATE TABLE tbl_f2_lim_bad (c1 int, c2 int, c3 int, c4 int, c5 int, c6 int) USING sift_table;
CREATE TABLE tbl_f2_lim_ok (c1 int, c2 int, c3 int, c4 int, c5 int) USING sift_table;
INSERT INTO tbl_f2_lim_ok VALUES (1, 2, 3, 4, 5);
ALTER TABLE tbl_f2_lim_ok ADD COLUMN c6 int;
SELECT count(*), sum(c1) FROM tbl_f2_lim_ok;
RESET sift.test_limits;
DROP TABLE tbl_f2_lim_ok;

-- defaults_attnum & defaults_bytes on Format 2 ALTER TABLE ADD COLUMN .. DEFAULT
CREATE TABLE tbl_def_lim (a int) USING sift_table;
INSERT INTO tbl_def_lim VALUES (1), (2);
SET sift.test_limits = 'defaults_bytes=8,defaults_attnum=3';
ALTER TABLE tbl_def_lim ADD COLUMN b text DEFAULT '12345678';
ALTER TABLE tbl_def_lim ADD COLUMN c text DEFAULT '123456789';
ALTER TABLE tbl_def_lim ADD COLUMN d int DEFAULT 7;
ALTER TABLE tbl_def_lim ADD COLUMN e int DEFAULT 9;
SELECT a, b, d FROM tbl_def_lim ORDER BY a;
RESET sift.test_limits;
DROP TABLE tbl_def_lim;

-- rowlock_rel_rows, rowlock_part_rel, rowlock_staged: escalation at exact bounds
SET sift.test_limits = 'f2_granule_rows=4,rowlock_rel_rows=3,rowlock_part_rel=2,rowlock_staged=2';
CREATE TABLE tbl_lock_lim (k int, v int) USING sift_table;
INSERT INTO tbl_lock_lim SELECT g % 3, g FROM generate_series(1, 6) g;
INSERT INTO tbl_lock_lim SELECT g % 3, g FROM generate_series(7, 12) g;
BEGIN;
SELECT k, v FROM tbl_lock_lim WHERE k = 0 FOR UPDATE;
UPDATE tbl_lock_lim SET v = v + 100 WHERE k IN (0, 1, 2);
SELECT count(*), sum(v) FROM tbl_lock_lim;
COMMIT;
RESET sift.test_limits;
DROP TABLE tbl_lock_lim;

-- Format 1: tbl_key_order_cols & table_vblocks
SET sift.test_create_format1 = on;
SET sift.test_limits = 'tbl_key_order_cols=2';
CREATE TABLE tbl_ko_ok (a int, b int, c int) USING sift_table;
SELECT sift.table_set_option('tbl_ko_ok', 'key_order', 'a, b');
SELECT sift.table_set_option('tbl_ko_ok', 'key_order', 'a, b, c');
DROP TABLE tbl_ko_ok;
RESET sift.test_limits;

SET sift.test_limits = 'tbl_wbuf_min_kb=32,table_vblocks=256';
CREATE TABLE tbl_vb_lim (id int, body text) USING sift_table;
SELECT sift.table_set_option('tbl_vb_lim', 'write_buffer_limit', '32');
INSERT INTO tbl_vb_lim SELECT g, repeat('x', 512) FROM generate_series(1, 30) g;
INSERT INTO tbl_vb_lim SELECT g, repeat('x', 512) FROM generate_series(31, 400) g;
RESET sift.test_limits;
RESET sift.test_create_format1;
DROP TABLE tbl_vb_lim;

DROP EXTENSION pg_sift_test;
