\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
CREATE EXTENSION dblink;
SET sift.agg_force = on;

CREATE TABLE dim_pairs (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO dim_pairs SELECT e, 1 + e % 9 FROM generate_series(1, 400) e;
INSERT INTO dim_pairs SELECT e, 1 + (e + 4) % 9 FROM generate_series(1, 400) e WHERE e % 7 = 0;
INSERT INTO dim_pairs SELECT e, 1 + e % 9 FROM generate_series(501, 1067) e;

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int,
	event_date date,
	amount numeric(12,2),
	score float8,
	status int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts
SELECT i,
	CASE WHEN i % 53 = 0 THEN NULL ELSE 1 + (i * 7919) % 400 END,
	DATE '2024-01-01' + i % 500,
	CASE WHEN i % 11 = 0 THEN NULL ELSE (i % 700) / 4.0 END,
	CASE WHEN i % 13 = 0 THEN NULL ELSE (i % 90) * 0.5 END,
	i % 5
FROM generate_series(1, 12000) i;

CREATE INDEX facts_s ON facts USING sift_col (id, entity_id, event_date, amount, score, status)
	WITH (key_order = 'entity_id, event_date', scope = 'group_id: entity_id -> dim_pairs(entity_id, group_id)', track_changes = 'ctid');
ANALYZE facts;
ANALYZE dim_pairs;

-- 1. Capability bit SIFT_F23_PAIR_JOURNAL (bit 35) is stamped on Format 2.3 scope index
SELECT (compat_flags & (1::bigint << 35)) <> 0 AS has_f23_pair_journal
FROM sift._test_f2_meta_caps('facts_s');

CREATE FUNCTION public.pj_work(OUT pages bigint, OUT records bigint, OUT skipped bigint)
RETURNS record AS '$libdir/pg_sift', 'sift_test_journal_work' LANGUAGE C;

-- 2. Generate 16+ sealed pair-journal pages for group_id = 5
INSERT INTO dim_pairs SELECT i, 5 FROM generate_series(2000, 6095) i;

-- 3. Cold backend 1: first query for unrelated group_id = 4 must skip sealed pages in O(1) via durable directory
SELECT dblink_connect('cold1', format('dbname=%L user=%L port=%L host=%L',
	current_database(), current_user, current_setting('port'),
	split_part(current_setting('unix_socket_directories'), ',', 1)));
SELECT dblink_exec('cold1', 'SET sift.agg_force = on');
SELECT c.cnt, c.tot
FROM dblink('cold1',
	'SELECT count(*)::bigint, sum(f.amount)::numeric FROM facts f JOIN dim_pairs dp USING (entity_id) WHERE dp.group_id = 4')
	AS c(cnt bigint, tot numeric)
\gset cold1_
SELECT count(*)::bigint = :cold1_cnt AND sum(f.amount)::numeric = :cold1_tot AS cold1_parity
FROM facts f JOIN dim_pairs dp USING (entity_id) WHERE dp.group_id = 4;
SELECT pages = 1 AND records < 256 AND skipped >= 15 AS cold1_o1_tag_skip
FROM dblink('cold1', 'SELECT pages, records, skipped FROM public.pj_work()')
	AS w(pages bigint, records bigint, skipped bigint);
SELECT dblink_disconnect('cold1');

-- 4. Visibility parity across concurrent uncommitted writer, commit, savepoint rollback, and full rollback
\set q4 'SELECT count(*), sum(f.amount) FROM facts f JOIN dim_pairs dp USING (entity_id) WHERE dp.group_id = 4'
SELECT dblink_connect('writer', format('dbname=%L user=%L port=%L host=%L',
	current_database(), current_user, current_setting('port'),
	split_part(current_setting('unix_socket_directories'), ',', 1)));
SELECT dblink_exec('writer', 'BEGIN');
SELECT dblink_exec('writer', 'INSERT INTO dim_pairs VALUES (4, 4)');
SELECT pg_temp.derived_same(:'q4') AS parity_uncommitted;
SELECT dblink_exec('writer', 'COMMIT');
SELECT dblink_disconnect('writer');
SELECT pg_temp.derived_same(:'q4') AS parity_committed;

BEGIN;
INSERT INTO dim_pairs VALUES (2, 4);
SELECT pg_temp.derived_same(:'q4') AS parity_local_tx;
SAVEPOINT sp1;
INSERT INTO dim_pairs VALUES (5, 4);
DELETE FROM dim_pairs WHERE entity_id = 4 AND group_id = 4;
SELECT pg_temp.derived_same(:'q4') AS parity_subxact;
ROLLBACK TO SAVEPOINT sp1;
SELECT pg_temp.derived_same(:'q4') AS parity_after_sp_rollback;
ROLLBACK;
SELECT pg_temp.derived_same(:'q4') AS parity_after_tx_rollback;

BEGIN;
SAVEPOINT sp2;
INSERT INTO dim_pairs VALUES (6, 4);
RELEASE SAVEPOINT sp2;
COMMIT;
SELECT pg_temp.derived_same(:'q4') AS parity_subxact_commit;

-- 5. Cold backend 2: XID-range skipping after scope refresh (tag matches all old sealed pages, XID skips them)
REINDEX INDEX facts_s;
INSERT INTO dim_pairs VALUES (9, 8);
SELECT dblink_connect('cold2', format('dbname=%L user=%L port=%L host=%L',
	current_database(), current_user, current_setting('port'),
	split_part(current_setting('unix_socket_directories'), ',', 1)));
SELECT dblink_exec('cold2', 'SET sift.agg_force = on');
SELECT c.cnt, c.tot
FROM dblink('cold2',
	'SELECT count(*)::bigint, sum(f.amount)::numeric FROM facts f JOIN dim_pairs dp USING (entity_id) WHERE dp.group_id = 5')
	AS c(cnt bigint, tot numeric)
\gset cold2_
SELECT count(*)::bigint = :cold2_cnt AND sum(f.amount)::numeric = :cold2_tot AS cold2_parity
FROM facts f JOIN dim_pairs dp USING (entity_id) WHERE dp.group_id = 5;
SELECT pages = 1 AND skipped >= 15 AS cold2_o1_xid_skip
FROM dblink('cold2', 'SELECT pages, records, skipped FROM public.pj_work()')
	AS w(pages bigint, records bigint, skipped bigint);
SELECT dblink_disconnect('cold2');

-- 6. VACUUM rewrite of pair journal preserves durable directory and passes sift.check
INSERT INTO dim_pairs SELECT i, 7 FROM generate_series(7000, 8200) i;
VACUUM dim_pairs;
SELECT dblink_connect('cold3', format('dbname=%L user=%L port=%L host=%L',
	current_database(), current_user, current_setting('port'),
	split_part(current_setting('unix_socket_directories'), ',', 1)));
SELECT dblink_exec('cold3', 'SET sift.agg_force = on');
SELECT c.cnt, c.tot
FROM dblink('cold3',
	'SELECT count(*)::bigint, sum(f.amount)::numeric FROM facts f JOIN dim_pairs dp USING (entity_id) WHERE dp.group_id = 4')
	AS c(cnt bigint, tot numeric)
\gset cold3_
SELECT count(*)::bigint = :cold3_cnt AND sum(f.amount)::numeric = :cold3_tot AS cold3_parity
FROM facts f JOIN dim_pairs dp USING (entity_id) WHERE dp.group_id = 4;
SELECT pages <= 2 AND skipped >= 4 AS cold3_o1_after_vacuum
FROM dblink('cold3', 'SELECT pages, records, skipped FROM public.pj_work()')
	AS w(pages bigint, records bigint, skipped bigint);
SELECT dblink_disconnect('cold3');

SELECT count(*) = 0 AS facts_check_clean FROM sift.check('facts_s', true);
WITH jidx AS MATERIALIZED (
	SELECT c.oid
	FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
	JOIN pg_am a ON a.oid = c.relam
	WHERE i.indrelid = 'dim_pairs'::regclass AND a.amname = 'sift_col'
)
SELECT count(*) = 1 AND bool_and(NOT EXISTS (SELECT 1 FROM sift.check(jidx.oid, true))) AS journal_check_clean
FROM jidx;

SELECT count(*) = 5 AND bool_and(
	CASE WHEN resource_id = 'relocate_pjdir_page.visits' THEN backend_visits >= 0 ELSE backend_visits > 0 END
) AS dir_phases_recorded
FROM sift._test_phases()
WHERE phase_id = 'col.journal.dir' AND unit = 'count'
  AND resource_id IN (
	'journal_dir_sync.visits',
	'tomb_journal_dir_append.visits',
	'tomb_collect_dir_extents.visits',
	'rewrite_dir_push.visits',
	'relocate_pjdir_page.visits'
  );

DROP FUNCTION public.pj_work();
DROP TABLE facts, dim_pairs;
DROP EXTENSION dblink, pg_sift_test, pg_sift;
