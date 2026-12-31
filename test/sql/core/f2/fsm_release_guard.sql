-- R4: FSM release-guard (out-of-range, duplicate batch, double-release while queued/free) and SiftUncommittedGuard rollback/unwind vs orphan sweep.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION pg_temp.state_of(stmt text) RETURNS text LANGUAGE plpgsql AS
$$ BEGIN EXECUTE stmt; RETURN 'ok'; EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE; END $$;

CREATE FUNCTION pg_temp.big_txt(i int) RETURNS text LANGUAGE sql IMMUTABLE AS
$$ SELECT string_agg(md5((i * 1000 + g)::text), '') FROM generate_series(1, 512) g $$;

CREATE TABLE r4_t (id int PRIMARY KEY, v int, pad text) WITH (autovacuum_enabled = false);
INSERT INTO r4_t SELECT g, g % 50, md5(g::text) FROM generate_series(1, 2000) g;
CREATE INDEX r4_idx ON r4_t USING sift_col (id, v);
VACUUM r4_t;
CREATE INDEX r4_proj ON r4_t USING sift_proj (v) INCLUDE (id);
DELETE FROM r4_t WHERE id BETWEEN 1501 AND 1800;

-- 1. Release guard rejects out-of-range blocks (metapage / allocator root) and duplicate releases (queued or free) under on_corruption = error
SET sift.on_corruption = error;
SELECT pg_temp.state_of($$SELECT sift._test_f2_release('r4_idx', 0, 1, 'none')$$) <> 'ok' AS guard_rejects_meta;
SELECT pg_temp.state_of($$SELECT sift._test_f2_release('r4_idx', 1, 1, 'none')$$) <> 'ok' AS guard_rejects_root;

SELECT (a).start AS rel_blk FROM (SELECT sift._test_f2_alloc('r4_idx', 4) AS a) q \gset
SELECT sift._test_f2_release('r4_idx', :rel_blk, 4, 'none') IS NOT NULL AS first_release_ok;
SELECT pg_temp.state_of($$SELECT sift._test_f2_release('r4_idx', $$ || :rel_blk || $$, 4, 'none')$$) <> 'ok' AS guard_rejects_queued_dup;
SELECT sift._test_f2_reclaim('r4_idx') >= 4 AS reclaimed_ok;
SELECT pg_temp.state_of($$SELECT sift._test_f2_release('r4_idx', $$ || :rel_blk || $$, 4, 'none')$$) <> 'ok' AS guard_rejects_free_dup;
RESET sift.on_corruption;
SELECT count(*) = 0 AS clean_after_guard_checks FROM sift.check('r4_idx', true);

-- 2. Uncommitted allocations released quietly on manifest commit failure (SiftUncommittedGuard) without leaking blocks
SELECT used_blocks AS base_used FROM sift.space('r4_idx') \gset
SET sift.test_dsm_fail = 'manifest_reserve';
SELECT pg_temp.state_of($$INSERT INTO r4_t SELECT g, g, md5(g::text) FROM generate_series(2001, 2200) g$$) <> 'ok' AS insert_aborted_reserve;
SELECT pg_temp.state_of($$VACUUM r4_t$$) <> 'ok' AS vac_aborted_reserve;
SET sift.test_dsm_fail = 'manifest_held';
SELECT pg_temp.state_of($$DELETE FROM r4_t WHERE id <= 200$$) <> 'ok' AS delete_aborted_held;
RESET sift.test_dsm_fail;

SELECT sift._test_f2_sweep('r4_idx') >= 0 AS sweep_after_rollbacks;
SELECT sift._test_f2_sweep('r4_idx') = 0 AS second_sweep_zero;
SELECT used_blocks <= :base_used + 4 AS no_uncommitted_leak FROM sift.space('r4_idx');
SELECT count(*) = 0 AS clean_after_rollbacks FROM sift.check('r4_idx', true);
SELECT count(*) AS rows_intact FROM r4_t;

-- 3. Uncommitted wide-blob + L0 slab rollback on sift_table under manifest failure
CREATE TABLE r4_tbl (id int PRIMARY KEY, v int, body text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO r4_tbl SELECT g, g, pg_temp.big_txt(g) FROM generate_series(1, 20) g;
SELECT used_blocks AS tbl_base FROM sift.space('r4_tbl') \gset

SET sift.test_dsm_fail = 'manifest_held';
SELECT pg_temp.state_of($$INSERT INTO r4_tbl SELECT g, g, pg_temp.big_txt(g) FROM generate_series(21, 320) g$$) <> 'ok' AS tbl_insert_aborted;
SELECT pg_temp.state_of($$DELETE FROM r4_tbl WHERE id <= 5$$) = 'ok' AS tbl_delete_staged_ok;
RESET sift.test_dsm_fail;

SELECT used_blocks <= :tbl_base + 24 AS tbl_pages_back_before_sweep FROM sift.space('r4_tbl');
SELECT sift._test_f2_sweep('r4_tbl') >= 0 AS tbl_sweep_ok;
SELECT used_blocks <= :tbl_base + 8 AS tbl_no_leak FROM sift.space('r4_tbl');
SELECT count(*) = 0 AS tbl_clean FROM sift.check('r4_tbl', true);
SELECT count(*) AS tbl_rows_intact FROM r4_tbl;

-- the rows from before the savepoint keep their pages, those of the failed statement give theirs back
SELECT used_blocks AS tbl_base FROM sift.space('r4_tbl') \gset
BEGIN;
INSERT INTO r4_tbl SELECT g, g, pg_temp.big_txt(g) FROM generate_series(401, 405) g;
SAVEPOINT s;
SET LOCAL sift.test_dsm_fail = 'manifest_held';
INSERT INTO r4_tbl SELECT g, g, pg_temp.big_txt(g) FROM generate_series(501, 800) g;
ROLLBACK TO s;
COMMIT;
SELECT used_blocks <= :tbl_base + 40 AS tbl_pages_back FROM sift.space('r4_tbl');
SELECT count(*) AS rows_before_savepoint, count(*) FILTER (WHERE body = pg_temp.big_txt(id)) AS intact FROM r4_tbl WHERE id > 400;
SELECT count(*) = 0 AS tbl_clean FROM sift.check('r4_tbl', true);

-- 4. Explicit leaked extent is swept back cleanly
SELECT (sift._test_f2_alloc('r4_idx', 5)).start IS NOT NULL AS leaked_ok;
SELECT sift._test_f2_sweep('r4_idx') = 5 AS sweep_freed_5;
SELECT count(*) = 0 AS clean_after_sweep FROM sift.check('r4_idx', true);

-- 5. Unwinding a guard whose extents outgrew its inline array releases every page and nothing next to the array
SELECT sift._test_f2_release_uncommitted('r4_idx', 40);
SELECT sift._test_f2_sweep('r4_idx') = 0 AS unwound_leaves_no_orphan;
SELECT count(*) = 0 AS clean_after_unwind FROM sift.check('r4_idx', true);

DROP TABLE r4_t, r4_tbl;
RESET sift.async_maintenance;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
