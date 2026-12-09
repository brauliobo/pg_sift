-- R6: Unified block_walk parity between sift.check, sift.col_extents, and FSM orphan sweep across col_delta, blobs, scope, proj, L0 slabs, delvecs, and journal.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION pg_temp.big_txt(i int) RETURNS text LANGUAGE sql IMMUTABLE AS
$$ SELECT string_agg(md5((i * 1000 + g)::text), '') FROM generate_series(1, 512) g $$;

-- 1. Rich sift_col index with scope, journal (connect), projections, packed parts, delvecs, and L0 slab
CREATE TABLE r6_dim (k int PRIMARY KEY, tag int) WITH (autovacuum_enabled = false);
INSERT INTO r6_dim SELECT g, g % 5 FROM generate_series(1, 200) g;
CREATE INDEX r6_dim_idx ON r6_dim USING sift_col (k, tag);

CREATE TABLE r6_scope (entity_id int, group_id int, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false);
INSERT INTO r6_scope SELECT g, 1 + g % 4 FROM generate_series(1, 200) g;
CREATE INDEX r6_scope_idx ON r6_scope USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid');

CREATE TABLE r6_fact (id int PRIMARY KEY, k int, entity_id int, grp int, val int) WITH (autovacuum_enabled = false);
INSERT INTO r6_fact SELECT g, 1 + g % 200, 1 + g % 200, g % 10, g FROM generate_series(1, 2000) g;
VACUUM (FREEZE) r6_dim, r6_scope, r6_fact;
CREATE INDEX r6_fact_idx ON r6_fact USING sift_col (id, k, entity_id, grp, val)
  WITH (key_order = 'id', connect = 'k -> r6_dim(k)', scope = 'group_id: entity_id -> r6_scope(entity_id, group_id) max_multiplicity(4)');
CREATE INDEX r6_fact_proj ON r6_fact USING sift_proj (grp) INCLUDE (id, val);
DELETE FROM r6_fact WHERE id % 5 = 0;
INSERT INTO r6_fact SELECT 10000 + g, 1 + g % 200, 1 + g % 200, g % 10, g FROM generate_series(1, 40) g;
UPDATE r6_dim SET tag = tag + 1 WHERE k % 10 = 0;
UPDATE r6_scope SET group_id = group_id + 1 WHERE entity_id % 10 = 0;

SELECT count(*) = 0 AS idx_check_clean FROM sift.check('r6_fact_idx', true);
SELECT sift._test_f2_sweep('r6_fact_idx') = 0 AS idx_sweep_keeps_all;
SELECT count(DISTINCT what) >= 4 AS idx_has_rich_extents,
       bool_or(what = 'delvec') AS idx_has_delvec,
       bool_or(what = 'slab') AS idx_has_slab,
       bool_or(what = 'scope_dir') AS idx_has_scope_dir,
       bool_or(what = 'scope') AS idx_has_scope
FROM sift.col_extents('r6_fact_idx');

SELECT count(*) = 0 AS proj_check_clean FROM sift.check('r6_fact_proj', true);
SELECT sift._test_f2_sweep('r6_fact_proj') = 0 AS proj_sweep_keeps_all;
SELECT bool_or(what = 'proj_dir') AS proj_has_dir,
       bool_or(what = 'proj_part') AS proj_has_part
FROM sift.col_extents('r6_fact_proj');

SELECT count(*) = 0 AS dim_check_clean FROM sift.check('r6_dim_idx', true);
SELECT sift._test_f2_sweep('r6_dim_idx') = 0 AS dim_sweep_keeps_all;
SELECT bool_or(what = 'journal') AS dim_has_journal FROM sift.col_extents('r6_dim_idx');

-- Leak 3 blocks and confirm sweep frees only the 3 leaked blocks without touching any walked structure
SELECT (sift._test_f2_alloc('r6_fact_idx', 3)).start IS NOT NULL AS idx_leaked_3;
SELECT sift._test_f2_sweep('r6_fact_idx') = 3 AS idx_sweep_freed_only_3;
SELECT count(*) = 0 AS idx_check_clean_after FROM sift.check('r6_fact_idx', true);

-- 2. sift_table with wide blobs, col_delta chains, delvecs, and L0 slabs
CREATE TABLE r6_tbl (id int PRIMARY KEY, v int, body text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO r6_tbl SELECT g, g % 20, pg_temp.big_txt(g) FROM generate_series(1, 600) g;
DELETE FROM r6_tbl WHERE id <= 300;
UPDATE r6_tbl SET v = v + 100 WHERE id > 300 AND id % 5 = 0;
INSERT INTO r6_tbl SELECT 1000 + g, g, pg_temp.big_txt(1000 + g) FROM generate_series(1, 10) g;

SELECT count(*) = 0 AS tbl_check_clean FROM sift.check('r6_tbl', true);
SELECT sift._test_f2_sweep('r6_tbl') = 0 AS tbl_sweep_keeps_all;
SELECT bool_or(what = 'wide') AS tbl_has_wide,
       bool_or(what = 'col_delta') AS tbl_has_col_delta,
       bool_or(what = 'delvec') AS tbl_has_delvec,
       bool_or(what = 'slab') AS tbl_has_slab
FROM sift.col_extents('r6_tbl');

DROP TABLE r6_fact, r6_scope, r6_dim, r6_tbl;
RESET sift.async_maintenance;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
