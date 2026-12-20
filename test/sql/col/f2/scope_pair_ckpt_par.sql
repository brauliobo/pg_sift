\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION dblink;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_limits = 'f2_granule_rows=64';

-- 1. Durable pair checkpoints: >2,048 pair edits + journal overflow/trim
--    must merge-diff the pair relation incrementally and leave control keys untouched.
CREATE TABLE ckpt_members (member int, grp int, PRIMARY KEY (member, grp));
-- Edited group 1: members 1..20 have fact rows; members 21..2500 are pair-only initially.
INSERT INTO ckpt_members SELECT i, 1 FROM generate_series(1, 2500) i;
-- Control groups 2..10: 90 members (10001..10090) with 18,000 fact rows.
INSERT INTO ckpt_members SELECT 10000 + i, 2 + (i - 1) / 10 FROM generate_series(1, 90) i;

CREATE TABLE ckpt_facts (id int, member int, day date, kind int, score int)
	WITH (parallel_workers = 2);
CREATE INDEX ckpt_base ON ckpt_facts USING sift_col (id, member, day, kind, score)
	WITH (key_order = 'member, day', preagg = 'off', track_changes = 'ctid');
-- 200 rows for edited group 1 (members 1..20)
INSERT INTO ckpt_facts
SELECT i, 1 + (i - 1) % 20, date '2025-01-01' + i % 60, i % 3, i % 17
FROM generate_series(1, 200) i;
-- 18,000 rows for control groups 2..10 (members 10001..10090)
INSERT INTO ckpt_facts
SELECT 1000 + i, 10001 + (i - 1) % 90, date '2025-01-01' + i % 60, i % 3, i % 19
FROM generate_series(1, 18000) i;
VACUUM (FREEZE, ANALYZE) ckpt_facts, ckpt_members;

SELECT $$SELECT kind, count(*), sum(score), min(score), max(score) FROM ckpt_facts
WHERE member IN (SELECT member FROM ckpt_members WHERE grp = 1)
GROUP BY kind$$ AS q1,
$$SELECT kind, count(*), sum(score), min(score), max(score) FROM ckpt_facts
WHERE member IN (SELECT member FROM ckpt_members WHERE grp = 5)
GROUP BY kind$$ AS q5 \gset

SET maintenance_work_mem = '64MB';
SET max_parallel_maintenance_workers = 0;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
CREATE INDEX ckpt_scope ON ckpt_facts USING sift_scope (member, day)
	WITH (base = 'ckpt_base', pairs = 'ckpt_members(member, grp)', dims = 'kind',
		measures = 'score', ring_cols = 'id, kind, score', topk = '16', refresh = 'manual');
SELECT row_decodes AS scope_full_decodes FROM sift._test_f2_scope_build_stats(true) \gset

-- Perform >2,048 pair edits AND trim/reset the journal (REINDEX journal) on group 1 only.
DELETE FROM ckpt_members WHERE grp = 1 AND member BETWEEN 16 AND 2500;
SELECT c.oid::regclass AS ckpt_journal
FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid JOIN pg_am am ON am.oid = c.relam
WHERE i.indrelid = 'ckpt_members'::regclass AND am.amname = 'sift_col' \gset
REINDEX INDEX :ckpt_journal;

SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT busy FROM sift.maintain('ckpt_scope') \g /dev/null
SELECT 'scope overflow incremental', last_mode, s.full = 0,
	row_decodes * 4 < :scope_full_decodes,
	pg_temp.derived_same(:'q1'), pg_temp.derived_same(:'q5'),
	pg_temp.derived_uses(pg_temp.derived_plan(:'q1'), 'ckpt_scope'),
	pg_temp.derived_uses(pg_temp.derived_plan(:'q5'), 'ckpt_scope')
FROM sift._test_f2_scope_build_stats(false) s;

-- Also verify attached sift_col scope (previously skipped SEC_SCOPE_MEMBER_KEYS due to from_btree)
CREATE INDEX ckpt_col ON ckpt_facts USING sift_col (id, member, day, kind, score)
	WITH (key_order = 'member, day', preagg = 'off', track_changes = 'ctid',
		scope = 'grp: member -> ckpt_members(member, grp)');
SELECT row_decodes AS col_full_decodes FROM sift._test_f2_scope_build_stats(true) \gset

-- Overflow/trim journal + edit group 1 (control groups 2..10 untouched)
DELETE FROM ckpt_members WHERE grp = 1 AND member BETWEEN 11 AND 15;
REINDEX INDEX :ckpt_journal;

SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT sift._test_f2_scope_refresh('ckpt_col', true) > 0 AS col_refreshed \gset
SELECT 'col overflow incremental', :'col_refreshed'::bool, last_mode, s.full = 0,
	row_decodes * 4 < :col_full_decodes,
	pg_temp.derived_same(:'q1'), pg_temp.derived_same(:'q5')
FROM sift._test_f2_scope_build_stats(false) s;
DROP INDEX ckpt_col;

-- 2. Multiset pair checkpoint: duplicate (member, grp) rows with multiplicity changes
--    on group 1 while control groups 2..10 stay untouched after journal trim/overflow.
CREATE TABLE ckpt_multi (member int NOT NULL, grp int NOT NULL);
CREATE INDEX ckpt_multi_ix ON ckpt_multi (member, grp);
INSERT INTO ckpt_multi SELECT i, 1 FROM generate_series(1, 20) i;
INSERT INTO ckpt_multi SELECT i, 1 FROM generate_series(1, 20) i;
INSERT INTO ckpt_multi SELECT 10000 + i, 2 + (i - 1) / 10 FROM generate_series(1, 90) i;
INSERT INTO ckpt_multi SELECT 10000 + i, 2 + (i - 1) / 10 FROM generate_series(1, 90) i;
VACUUM (FREEZE, ANALYZE) ckpt_multi;

SELECT $$SELECT f.kind, count(*), sum(f.score) FROM ckpt_facts f
JOIN ckpt_multi m ON m.member = f.member WHERE m.grp = 1 GROUP BY f.kind$$ AS mq1,
$$SELECT f.kind, count(*), sum(f.score) FROM ckpt_facts f
JOIN ckpt_multi m ON m.member = f.member WHERE m.grp = 5 GROUP BY f.kind$$ AS mq5 \gset

SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
CREATE INDEX ckpt_multi_scope ON ckpt_facts USING sift_scope (member, day)
	WITH (base = 'ckpt_base', pairs = 'ckpt_multi(member, grp)', dims = 'kind',
		measures = 'score', topk = '16', refresh = 'manual');
SELECT row_decodes AS multi_full_decodes FROM sift._test_f2_scope_build_stats(true) \gset

-- Change multiplicity of members 1..5 in grp 1 from 2 -> 3 and trim/reset journal
INSERT INTO ckpt_multi SELECT i, 1 FROM generate_series(1, 5) i;
SELECT c.oid::regclass AS multi_journal
FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid JOIN pg_am am ON am.oid = c.relam
WHERE i.indrelid = 'ckpt_multi'::regclass AND am.amname = 'sift_col' \gset
REINDEX INDEX :multi_journal;

SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT busy FROM sift.maintain('ckpt_multi_scope') \g /dev/null
SELECT 'multiset overflow incremental', last_mode, s.full = 0,
	row_decodes * 4 < :multi_full_decodes,
	pg_temp.derived_same(:'mq1'), pg_temp.derived_same(:'mq5')
FROM sift._test_f2_scope_build_stats(false) s;

-- 3a. Parallel full rebuild on standalone derived refresh (scope/am.c)
CREATE TABLE ckpt_tbl (id int, member int, day date, kind int, score int) USING sift_table;
INSERT INTO ckpt_tbl SELECT id, member, day, kind, score FROM ckpt_facts;
VACUUM (FREEZE, ANALYZE) ckpt_tbl;
CREATE INDEX ckpt_tbl_scope ON ckpt_tbl USING sift_scope (member, day)
	WITH (pairs = 'ckpt_members(member, grp)', dims = 'kind',
		measures = 'score', topk = '16', refresh = 'manual');
ALTER TABLE ckpt_tbl ADD COLUMN extra int DEFAULT 0;

SELECT $$SELECT kind, count(*), sum(score), min(score), max(score) FROM ckpt_tbl
WHERE member IN (SELECT member FROM ckpt_members WHERE grp = 1)
GROUP BY kind$$ AS tq1,
$$SELECT kind, count(*), sum(score), min(score), max(score) FROM ckpt_tbl
WHERE member IN (SELECT member FROM ckpt_members WHERE grp = 5)
GROUP BY kind$$ AS tq5 \gset

SET max_parallel_maintenance_workers = 2;
SET sift.test_par_workers = 0;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT busy FROM sift.maintain('ckpt_tbl_scope') \g /dev/null
SELECT 'par standalone rebuild', last_mode,
	current_setting('sift.test_par_workers')::int > 0,
	pg_temp.derived_same(:'tq1'), pg_temp.derived_same(:'tq5'),
	NOT EXISTS (SELECT FROM sift.check('ckpt_tbl_scope', true))
FROM sift._test_f2_scope_build_stats(false) s;

-- 3b. Maintenance-compatible lock mode + internal cube rebuild routing:
--     compact all live parts of ckpt_col_par so rebuild_cost routes the internal cube rebuild
--     through parallel full rebuild while an AccessExclusiveLock DDL waiter is ALREADY queued.
--     A serial build makes one part whatever workers launch; a second part overlapping every
--     granule of it makes the compaction rewrite them all.
SET max_parallel_maintenance_workers = 0;
CREATE INDEX ckpt_col_par ON ckpt_facts USING sift_col (id, member, day, kind, score)
	WITH (key_order = 'member, day', preagg = 'off', track_changes = 'ctid',
		scope = 'grp: member -> ckpt_members(member, grp)');
INSERT INTO ckpt_facts SELECT * FROM ckpt_facts WHERE id % 8 = 0;
VACUUM ckpt_facts;
WITH gens AS (
	SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('ckpt_col_par', 1, NULL)
)
SELECT done FROM gens, sift._test_f2_compact('ckpt_col_par', 1, NULL, gens.ids) \g /dev/null

SELECT dblink_connect('par_maint', format('host=%s port=%s dbname=%s user=%s',
	current_setting('unix_socket_directories'), current_setting('port'), current_database(), current_user)) AS c1 \gset
SELECT dblink_connect('ddl_waiter', format('host=%s port=%s dbname=%s user=%s',
	current_setting('unix_socket_directories'), current_setting('port'), current_database(), current_user)) AS c2 \gset

SELECT dblink_exec('par_maint', 'SET maintenance_work_mem = ''64MB''') \g /dev/null
SELECT dblink_exec('par_maint', 'SET max_parallel_maintenance_workers = 2') \g /dev/null
SELECT dblink_exec('par_maint', 'SET sift.test_par_workers = 0') \g /dev/null
SELECT dblink_exec('par_maint', 'BEGIN') \g /dev/null
SELECT dblink_exec('par_maint', 'LOCK TABLE ckpt_facts IN ACCESS SHARE MODE') \g /dev/null
SELECT dblink_send_query('ddl_waiter', 'BEGIN; LOCK TABLE ckpt_facts IN ACCESS EXCLUSIVE MODE; COMMIT;') \g /dev/null
DO $$
DECLARE deadline timestamptz := clock_timestamp() + interval '15 seconds';
BEGIN
	WHILE NOT EXISTS (SELECT FROM pg_locks WHERE relation = 'ckpt_facts'::regclass
		AND mode = 'AccessExclusiveLock' AND NOT granted) LOOP
		IF clock_timestamp() >= deadline THEN
			RAISE EXCEPTION 'ddl_waiter did not queue on ckpt_facts';
		END IF;
		PERFORM pg_sleep(0.01);
	END LOOP;
END $$;

SELECT full_cnt, test_pw FROM dblink('par_maint',
	$$SELECT s.full, current_setting('sift.test_par_workers')::int
	  FROM (SELECT sift._test_f2_scope_build_stats(true)) reset_st,
	       LATERAL (SELECT sift._test_f2_scope_refresh('ckpt_col_par', true)) r,
	       LATERAL sift._test_f2_scope_build_stats(false) s$$)
	AS r(full_cnt int, test_pw int) \gset
SELECT dblink_exec('par_maint', 'COMMIT') \g /dev/null
SELECT outcome FROM dblink_get_result('ddl_waiter') AS r(outcome text) \gset
SELECT dblink_disconnect('par_maint') \g /dev/null
SELECT dblink_disconnect('ddl_waiter') \g /dev/null

SELECT 'par maint rebuild + queued ddl', :full_cnt > 0, :test_pw > 0,
	pg_temp.derived_same(:'q1'), pg_temp.derived_same(:'q5'),
	NOT EXISTS (SELECT FROM sift.check('ckpt_col_par', true));

-- 3c. Parallel scope merge path (merge_members / stitch_members / entity-month partition replay)
SET max_parallel_maintenance_workers = 2;
SET sift.test_par_workers = 0;
CREATE INDEX ckpt_col_par2 ON ckpt_facts USING sift_col (id, member, day, kind, score)
	WITH (key_order = 'member, day', preagg = 'off', track_changes = 'ctid',
		scope = 'grp: member -> ckpt_members(member, grp)');
DELETE FROM ckpt_facts WHERE id = 1;
VACUUM ckpt_facts;
WITH gens AS (
	SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('ckpt_col_par2', 1, NULL)
	WHERE level > 0
)
SELECT done FROM gens, sift._test_f2_compact('ckpt_col_par2', 1, NULL, gens.ids) \g /dev/null
SELECT sift._test_f2_scope_refresh('ckpt_col_par2', true) >= 0 AS par_merge_refreshed;
SELECT 'par merge', NOT EXISTS (SELECT FROM sift.check('ckpt_col_par2', true));

DROP TABLE ckpt_tbl, ckpt_facts, ckpt_members, ckpt_multi;
DROP EXTENSION dblink, pg_sift_test, pg_sift;
