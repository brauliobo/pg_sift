-- A prepared transaction that drops a sift_col index looks at the stores of its table at its prepare, under its own locks: the next transaction of the session, which has nothing to do
-- with the table, commits without waiting for the lock the prepared transaction holds on it.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
\set VERBOSITY terse
-- The shared dictionary probe needs a Format 2 index. Reconnecting restores the cluster format for the drop batches.
SET sift.test_create_format1 = off;
CREATE TABLE ev (id int8, tenant_id int, v int);
INSERT INTO ev SELECT i, i % 4, i % 100 FROM generate_series(1, 2000) i;
CREATE INDEX ev_col ON ev USING sift_col (id, tenant_id, v);

BEGIN;
DROP INDEX ev_col;
PREPARE TRANSACTION 's107_keystore';
SET lock_timeout = '2s';
CREATE TEMP TABLE unrelated (a int);
RESET lock_timeout;
SELECT count(*) AS prepared FROM pg_prepared_xacts WHERE gid = 's107_keystore';
ROLLBACK PREPARED 's107_keystore';
SELECT count(*) AS index_kept FROM pg_class WHERE relname = 'ev_col';
SELECT count(*) AS rows FROM ev WHERE tenant_id = 1;

\pset format unaligned
CREATE TEMP TABLE heap_twin AS TABLE ev;
SET sift.agg_force = on;
WITH restored AS (SELECT tenant_id, count(*), sum(v) FROM ev GROUP BY tenant_id),
     native AS (SELECT tenant_id, count(*), sum(v) FROM heap_twin GROUP BY tenant_id)
SELECT count(*) AS differences FROM (
    (TABLE restored EXCEPT ALL TABLE native) UNION ALL (TABLE native EXCEPT ALL TABLE restored)
) d;
RESET sift.agg_force;
\pset format aligned
CREATE TABLE pairs (member_id int, grp text, PRIMARY KEY (member_id, grp));
INSERT INTO pairs VALUES (1, 'one'), (2, 'two');
CREATE INDEX ev_scope ON ev USING sift_col (tenant_id, v)
	WITH (scope = 'grp: tenant_id -> pairs(member_id, grp)', track_changes = 'ctid');
VACUUM ANALYZE ev, pairs;

\c -
SET sift.test_col_dict_shared = 1;
SET sift.agg_force = on;
SELECT count(*) AS rows FROM ev e JOIN pairs p ON p.member_id = e.tenant_id WHERE p.grp = 'one';

\c -
SET sift.agg_force = on;
SELECT hits AS hits_before FROM sift.shared_memory() WHERE name = 'sift_col_dict_ring' \gset
SELECT count(*) AS rows FROM ev e JOIN pairs p ON p.member_id = e.tenant_id WHERE p.grp = 'two';
SELECT hits > :hits_before AS shared_run_hit FROM sift.shared_memory() WHERE name = 'sift_col_dict_ring';

-- with the event triggers of the extension off, the end of the transaction looks at what the dropped index leaves unused: a prepared transaction at its prepare, as a commit
-- does, so its scope journal goes with it
\pset format unaligned
SELECT count(*) AS journal_and_store FROM pg_class WHERE relname IN ('pairs_member_id_grp_sift_journal', 'pairs_grp_sift_values');
SELECT sift.ddl_hooks_enable(false) > 0 AS hooks_off;
BEGIN;
DROP INDEX ev_scope;
PREPARE TRANSACTION 's107_scope';
COMMIT PREPARED 's107_scope';
SELECT count(*) AS journal_and_store_left FROM pg_class WHERE relname IN ('pairs_member_id_grp_sift_journal', 'pairs_grp_sift_values');

SET client_min_messages = warning;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET maintenance_work_mem = '8MB';
SET work_mem = '4MB';
SET sift.async_maintenance = off;
CREATE FUNCTION pg_temp.drop_setup(n int, heaps int) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	FOR i IN 1..heaps LOOP
		EXECUTE format('CREATE TABLE drop_heap%s (id int) WITH (autovacuum_enabled = off)', i);
		EXECUTE format('INSERT INTO drop_heap%s VALUES (1)', i);
	END LOOP;
	FOR i IN 1..n LOOP
		EXECUTE format('CREATE INDEX drop_idx%s ON drop_heap%s USING sift_col (id) WITH (track_changes = %L)',
			i, (i - 1) % heaps + 1, CASE WHEN i = 1 THEN 'ctid' ELSE 'off' END);
	END LOOP;
	PERFORM sift._test_col_drop_stats(true);
END $$;

CREATE FUNCTION pg_temp.verify_drops(n int, heaps int, outcome text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	s record;
	done int := CASE WHEN outcome IN ('undo', 'abort') THEN 0 ELSE heaps END;
	runs int := CASE WHEN outcome = 'resident' OR n <= 8 THEN 0 ELSE (n + 7) / 8 END;
	vol int;
BEGIN
	SELECT * INTO STRICT s FROM sift._test_col_drop_stats(true);
	SELECT bound INTO STRICT vol FROM sift._test_phases(jsonb_build_object('initial_runs', runs, 'encoded_bytes', n * 8))
	WHERE phase_id = 'col.index.drop.cleanup' AND resource_id = 'temp.written';
	IF outcome IN ('abort', 'undo') THEN
		runs := (n - 1) / 8;
		vol := runs * 8 * 8;
	END IF;
	IF (s.events, s.owners, s.deferred, s.unique_heaps, s.cleanups, s.runs, s.outstanding)
		<> (n, n, 0, done, done, runs, 0) OR s.peak_bytes NOT BETWEEN 1 AND 65536
		OR s.temp_written IS DISTINCT FROM vol OR s.temp_read <> (CASE WHEN outcome IN ('abort', 'undo') THEN 0 ELSE vol END)
		OR EXISTS (SELECT FROM pg_ls_tmpdir() WHERE name LIKE 'pgsql_tmp' || pg_backend_pid() || '.%') THEN
		RAISE EXCEPTION 'drop %: %', outcome, s;
	END IF;
	IF outcome = 'undo' AND EXISTS (SELECT FROM pg_locks l JOIN pg_class c
		ON l.relation = c.oid OR (l.classid = 'pg_class'::regclass AND l.objid = c.oid)
		WHERE l.pid IS NULL AND c.relname ~ '^drop_heap[0-9]+$') THEN
		RAISE EXCEPTION 'prepared a lock for a rolled-back drop';
	END IF;
	IF (SELECT count(*) FROM pg_class WHERE relname ~ '^drop_idx[0-9]+$') <>
		(CASE WHEN outcome IN ('commit', 'prepared') THEN 0 ELSE n END) THEN
		RAISE EXCEPTION 'wrong index count after %', outcome;
	END IF;
	IF outcome = 'rollback' AND EXISTS (SELECT FROM sift.check(to_regclass('drop_idx1'), true)) THEN
		RAISE EXCEPTION 'restored index failed verification';
	END IF;
	RETURN format('%s %s/%s cleaned=%s runs=%s read=%s written=%s', outcome, n, heaps,
		s.cleanups, s.runs, s.temp_read, s.temp_written);
END $$;

\set ECHO none
\pset tuples_only on
WITH cases AS (
	SELECT n, heaps, 'DROP INDEX ' || (SELECT string_agg('drop_idx' || i, ',' ORDER BY i DESC) FROM generate_series(1,n) i) AS remove,
		'DROP TABLE ' || (SELECT string_agg('drop_heap' || i, ',') FROM generate_series(1,heaps) i) AS clear,
		format('DO $do$ BEGIN PERFORM pg_temp.drop_setup(%s,%s); END $do$', n, heaps) AS setup,
		format('SELECT pg_temp.verify_drops(%s,%s,', n, heaps) AS verify
	FROM (VALUES (4), (16), (64)) sizes(n) CROSS JOIN LATERAL (VALUES (1), (n)) tables(heaps)
)
SELECT stmt FROM cases CROSS JOIN LATERAL unnest(ARRAY[
	setup, 'BEGIN', remove, 'PREPARE TRANSACTION ''drop_batch''', 'ROLLBACK PREPARED ''drop_batch''', verify || '''resident'')',
	'SET sift.test_limits = ''drop_events=8''',
	'BEGIN', 'SAVEPOINT sp', remove, 'ROLLBACK TO sp', 'PREPARE TRANSACTION ''drop_batch''',
	verify || '''undo'')', 'COMMIT PREPARED ''drop_batch''',
	'BEGIN', remove, 'ROLLBACK', verify || '''abort'')',
	'BEGIN', remove, 'PREPARE TRANSACTION ''drop_batch''', 'ROLLBACK PREPARED ''drop_batch''', verify || '''rollback'')',
	'BEGIN', remove, 'PREPARE TRANSACTION ''drop_batch''', 'COMMIT PREPARED ''drop_batch''', verify || '''prepared'')', clear,
	setup, 'BEGIN', remove, 'COMMIT', verify || '''commit'')', clear, 'RESET sift.test_limits'
]) WITH ORDINALITY u(stmt, ord) ORDER BY n, heaps, ord
\gexec
\pset tuples_only off
\pset format aligned
\set ECHO all
SELECT sift.ddl_hooks_enable(true) > 0 AS hooks_on;

DROP TABLE ev, pairs;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
