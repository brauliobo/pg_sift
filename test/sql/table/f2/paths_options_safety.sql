-- Safety of table_set_option(..., 'paths', ...), table_reset_option(..., 'paths'), and table_set_paths:
-- 1. >1,600 total leaves and 24-bit path hash collisions are rejected before persisting (never bricking the table),
--    conflict with existing sift.table_paths rows is rejected cleanly, and an invalid stored row can be recovered by reset/auto.
-- 2. Explicit transaction ROLLBACK / SAVEPOINT ROLLBACK after setting or resetting 'paths' never corrupts L0 slabs.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

-- 1a. 1,596 columns + 4 paths = 1,600 leaves succeeds; +5 paths = 1,601 fails cleanly without bricking
DO $$ BEGIN EXECUTE (SELECT format('CREATE TABLE t_max (doc jsonb, %s) USING sift_table WITH (autovacuum_enabled = false)', string_agg(format('c%s int', g), ', ')) FROM generate_series(1, 1595) g); END $$;
SELECT sift.table_set_option('t_max', 'paths', 'doc.a int4, doc.b int4, doc.c int4, doc.d int4') IS NOT NULL AS four_ok;
INSERT INTO t_max (doc, c1) VALUES ('{"a": 10, "b": 20}', 1);
SELECT sift.table_set_option('t_max', 'paths', 'doc.a int4, doc.b int4, doc.c int4, doc.d int4, doc.e int4');
SELECT c1, (doc->>'a')::int AS a FROM t_max;
SELECT sift.table_get_option('t_max', 'paths') AS kept_paths;

-- 1b. 24-bit path hash collision via table_set_option is rejected cleanly without bricking
SELECT sift.table_set_option('t_max', 'paths', 'doc->k3373 int, doc->k4084 int');
SELECT c1, (doc->>'a')::int AS a FROM t_max;
SELECT sift.table_set_option('t_max', 'paths', 'auto') IS NOT NULL AS auto_ok;
SELECT sift.table_reset_option('t_max', 'paths') IS NOT NULL AS reset_ok;
VACUUM t_max;
SELECT count(*) AS max_problems FROM sift.check('t_max'::regclass, true);
DROP TABLE t_max;

-- 1c. Invalid stored 'paths' row (e.g. from pre-fix or restore) can be recovered via table_reset_option and table_set_option(..., 'auto')
DO $$ BEGIN EXECUTE (SELECT format('CREATE TABLE t_rec (doc jsonb, %s) USING sift_table WITH (autovacuum_enabled = false)', string_agg(format('c%s int', g), ', ')) FROM generate_series(1, 1595) g); END $$;
INSERT INTO sift.table_option_values VALUES ('t_rec'::regclass, 'paths', 'doc.a int4, doc.b int4, doc.c int4, doc.d int4, doc.e int4');
SELECT sift.table_reset_option('t_rec', 'paths') IS NOT NULL AS reset_recovered;
INSERT INTO sift.table_option_values VALUES ('t_rec'::regclass, 'paths', 'doc.a int4, doc.b int4, doc.c int4, doc.d int4, doc.e int4');
SELECT sift.table_set_option('t_rec', 'paths', 'auto') IS NOT NULL AS auto_recovered;
INSERT INTO t_rec (doc, c1) VALUES ('{"a": 1}', 7);
SELECT c1 FROM t_rec;
SELECT count(*) AS rec_problems FROM sift.check('t_rec'::regclass, true);
DROP TABLE t_rec;

-- 1d. Bonus: table_set_option(..., 'paths', ...) rejects when sift.table_paths already has rows for the table
CREATE TABLE t_tp (id int, doc jsonb) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_paths('t_tp', 'doc', 'doc.a int4') IS NOT NULL AS tp_set;
SELECT sift.table_set_option('t_tp', 'paths', 'doc.b int4');
SELECT sift.table_set_paths('t_tp', 'doc', NULL) IS NOT NULL AS tp_cleared;
SELECT sift.table_set_option('t_tp', 'paths', 'doc.b int4') IS NOT NULL AS opt_after_clear;
DROP TABLE t_tp;

-- 2. Explicit transaction ROLLBACK / SAVEPOINT ROLLBACK after paths changes never corrupts L0 slabs
CREATE TABLE t_rb (id int, doc jsonb) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO t_rb SELECT i, jsonb_build_object('a', i, 'b', 'v' || i) FROM generate_series(1, 10) i;

-- 2a. ROLLBACK after table_set_option(..., 'paths', ...) + INSERT + SELECT (flushes stage)
BEGIN;
SELECT sift.table_set_option('t_rb', 'paths', 'doc.a int4, doc.b text') IS NOT NULL AS set_in_tx;
INSERT INTO t_rb VALUES (101, '{"a": 101, "b": "x"}');
SELECT count(*) AS tx_count FROM t_rb;
ROLLBACK;
SELECT count(*) AS after_set_rb_count FROM t_rb;
INSERT INTO t_rb VALUES (11, '{"a": 11, "b": "v11"}');
VACUUM t_rb;
SELECT count(*) AS after_set_rb_vac_count FROM t_rb;
SELECT count(*) AS set_rb_problems FROM sift.check('t_rb'::regclass, true);

-- 2b. Commit paths, seed active L0 slab, then ROLLBACK after table_reset_option(..., 'paths') + INSERT + SELECT
SELECT sift.table_set_option('t_rb', 'paths', 'doc.a int4, doc.b text') IS NOT NULL AS set_committed;
INSERT INTO t_rb VALUES (12, '{"a": 12, "b": "v12"}');
BEGIN;
SELECT sift.table_reset_option('t_rb', 'paths') IS NOT NULL AS reset_in_tx;
INSERT INTO t_rb VALUES (201, '{"a": 201, "b": "y"}');
SELECT count(*) AS tx_reset_count FROM t_rb;
ROLLBACK;
SELECT count(*) AS after_reset_rb_count FROM t_rb;
INSERT INTO t_rb VALUES (13, '{"a": 13, "b": "v13"}');
VACUUM t_rb;
SELECT count(*) AS after_reset_rb_vac_count FROM t_rb;
SELECT count(*) AS reset_rb_problems FROM sift.check('t_rb'::regclass, true);

-- 2c. SAVEPOINT + ROLLBACK TO SAVEPOINT around paths changes
BEGIN;
SELECT sift.table_reset_option('t_rb', 'paths') IS NOT NULL AS outer_reset;
SAVEPOINT sp1;
SELECT sift.table_set_option('t_rb', 'paths', 'doc.a int4') IS NOT NULL AS sp_set;
INSERT INTO t_rb VALUES (301, '{"a": 301}');
SELECT count(*) AS sp_count FROM t_rb;
ROLLBACK TO sp1;
INSERT INTO t_rb VALUES (302, '{"a": 302}');
SELECT count(*) AS after_sp1_count FROM t_rb;
ROLLBACK;
SELECT count(*) AS after_outer_rb_count FROM t_rb;
VACUUM t_rb;
SELECT count(*) AS sp_rb_problems FROM sift.check('t_rb'::regclass, true);

BEGIN;
SAVEPOINT sp2;
SELECT sift.table_reset_option('t_rb', 'paths') IS NOT NULL AS sp2_reset;
INSERT INTO t_rb VALUES (401, '{"a": 401}');
SELECT count(*) AS sp2_count FROM t_rb;
ROLLBACK TO sp2;
INSERT INTO t_rb VALUES (14, '{"a": 14, "b": "v14"}');
COMMIT;
SELECT count(*) AS after_sp2_commit_count FROM t_rb;
VACUUM t_rb;
SELECT count(*) AS sp2_commit_problems FROM sift.check('t_rb'::regclass, true);
DROP TABLE t_rb;

-- 2d. ROLLBACK after table_set_paths + INSERT + SELECT
CREATE TABLE t_rb2 (id int, doc jsonb) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO t_rb2 SELECT i, jsonb_build_object('a', i, 'b', 'v' || i) FROM generate_series(1, 5) i;
BEGIN;
SELECT sift.table_set_paths('t_rb2', 'doc', 'doc.a int4, doc.b text') IS NOT NULL AS set_paths_in_tx;
INSERT INTO t_rb2 VALUES (501, '{"a": 501, "b": "z"}');
SELECT count(*) AS tx_paths_count FROM t_rb2;
ROLLBACK;
SELECT count(*) AS after_paths_rb_count FROM t_rb2;
INSERT INTO t_rb2 VALUES (6, '{"a": 6, "b": "s6"}');
VACUUM t_rb2;
SELECT count(*) AS after_paths_rb_vac_count FROM t_rb2;
SELECT count(*) AS paths_rb_problems FROM sift.check('t_rb2'::regclass, true);
DROP TABLE t_rb2;
