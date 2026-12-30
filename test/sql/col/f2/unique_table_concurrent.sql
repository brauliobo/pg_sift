-- A concurrent unique index on a promoted format 2 sift_table, and a format 2 unique index on a format 1 sift_table.
-- Format 1 addresses are virtual blocks too. Indexed and sequential scans must agree with a snapshot from before a delete.
-- A sift_table offers bitmap scans starting in PostgreSQL 18.
CREATE EXTENSION pg_sift;
CREATE EXTENSION dblink;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
\pset tuples_only on

CREATE FUNCTION wait_gate(gate int) RETURNS void LANGUAGE plpgsql AS $$
DECLARE stop timestamptz := clock_timestamp() + interval '60 seconds';
BEGIN
	WHILE clock_timestamp() < stop LOOP
		IF EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory' AND classid = x'51F7'::int AND objid = gate AND objsubid = 2 AND NOT granted) THEN
			RETURN;
		END IF;
		PERFORM pg_sleep(0.010);
	END LOOP;
	RAISE EXCEPTION 'timed out waiting for gate %', gate;
END $$;

CREATE FUNCTION finish_dblink(conn text) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	LOOP
		PERFORM 1 FROM dblink_get_result(conn) AS t(r text);
		EXIT WHEN NOT FOUND;
	END LOOP;
END $$;

CREATE PROCEDURE scan_mode(indexed boolean) LANGUAGE plpgsql AS $$
DECLARE bitmap boolean := current_setting('server_version_num')::int >= 180000;
BEGIN
	SET sift.enable_agg = off;
	SET enable_indexonlyscan = off;
	PERFORM set_config('enable_seqscan', (NOT indexed)::text, false);
	PERFORM set_config('enable_indexscan', (indexed AND NOT bitmap)::text, false);
	PERFORM set_config('enable_bitmapscan', (indexed AND bitmap)::text, false);
END $$;

CREATE PROCEDURE assert_index_scan(sql text) LANGUAGE plpgsql AS $$
DECLARE plan text := ''; l text;
	node text := CASE WHEN current_setting('enable_bitmapscan')::boolean THEN 'Bitmap Index Scan' ELSE 'Index Scan' END;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || sql LOOP
		plan := plan || l || E'\n';
	END LOOP;
	IF position('->  ' || node in plan) = 0 THEN
		RAISE EXCEPTION 'expected %, got:%', node, E'\n' || plan;
	END IF;
END $$;

CREATE TABLE facts (id int, value_num int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, i FROM generate_series(1, 2000) i;
SELECT sift.promote('facts') >= 0 AS promoted;
VACUUM (FREEZE) facts;

SELECT dblink_connect('held', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('held', 'BEGIN ISOLATION LEVEL REPEATABLE READ');
SELECT n = 2000 AND s = 2001000 AS held_sees_all
FROM dblink('held', 'SELECT count(*)::bigint, sum(value_num)::bigint FROM facts') AS t(n bigint, s bigint);

DELETE FROM facts WHERE id IN (1, 2);
UPDATE facts SET value_num = value_num + 1 WHERE id = 3;
BEGIN;
DELETE FROM facts WHERE id = 4;
ROLLBACK;

DO $$ BEGIN PERFORM pg_advisory_lock(x'51F7'::int, 21); PERFORM pg_advisory_lock(x'51F7'::int, 20); END $$;
SELECT dblink_connect('cic', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('cic', 'SET sift.async_maintenance = off; SET max_parallel_maintenance_workers = 0; SET sift.test_create_format1 = off; SET sift.test_build_gate = on; SET statement_timeout = ''120s''');
SELECT dblink_send_query('cic', 'CREATE UNIQUE INDEX CONCURRENTLY facts_id ON facts USING sift_col (id) WITH (track_changes = off)');
DO $$ BEGIN PERFORM wait_gate(21); END $$;

SELECT dblink_connect('open', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('open', 'BEGIN');
SELECT dblink_exec('open', 'DELETE FROM facts WHERE id = 5');
SELECT n = 2000 AND s = 2001000 AS held_still_sees_all
FROM dblink('held', 'SELECT count(*)::bigint, sum(value_num)::bigint FROM facts') AS t(n bigint, s bigint);
DO $$ BEGIN PERFORM pg_advisory_unlock(x'51F7'::int, 21); END $$;

DO $$ BEGIN PERFORM wait_gate(20); END $$;
SELECT dblink_exec('open', 'ROLLBACK');
SELECT dblink_exec('held', 'COMMIT');
DO $$ BEGIN PERFORM pg_advisory_unlock(x'51F7'::int, 20); END $$;
DO $$ BEGIN PERFORM finish_dblink('cic'); END $$;
SELECT dblink_disconnect('open');
SELECT dblink_disconnect('held');
SELECT dblink_disconnect('cic');

SELECT indisvalid AND indisready AS concurrent_ready FROM pg_index WHERE indexrelid = 'facts_id'::regclass;
CALL scan_mode(true);
CALL assert_index_scan('SELECT count(*)::bigint, sum(value_num)::bigint FROM facts WHERE id > 0');
SELECT count(*) = 1998 AND sum(value_num) = 2000998 AS index_matches FROM facts WHERE id > 0;
CALL scan_mode(false);
SELECT count(*) = 1998 AND sum(value_num) = 2000998 AS seq_matches FROM facts;
RESET sift.enable_agg;
RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_indexonlyscan;
RESET enable_bitmapscan;

DROP TABLE facts;

-- Format 1: the unique index is format 2. The snapshot from before the delete is still open while both scans run.
SET sift.test_create_format1 = on;
CREATE TABLE facts (id int, value_num int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, i FROM generate_series(1, 1500) i;
SET sift.test_create_format1 = off;

SELECT dblink_connect('held', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('held', 'BEGIN ISOLATION LEVEL REPEATABLE READ');
SELECT n = 1500 AND s = 1125750 AS format1_sees_all
FROM dblink('held', 'SELECT count(*)::bigint, sum(value_num)::bigint FROM facts') AS t(n bigint, s bigint);
DELETE FROM facts WHERE id <= 400;
CREATE UNIQUE INDEX facts_id ON facts USING sift_col (id) WITH (track_changes = off);
SELECT indisvalid AS format1_ready FROM pg_index WHERE indexrelid = 'facts_id'::regclass;
SELECT dblink_exec('held', 'CALL scan_mode(false)');
SELECT n = 1500 AND s = 1125750 AS format1_held_seq
FROM dblink('held', 'SELECT count(*)::bigint, sum(value_num)::bigint FROM facts') AS t(n bigint, s bigint);
SELECT dblink_exec('held', 'CALL scan_mode(true)');
SELECT dblink_exec('held', $$CALL assert_index_scan('SELECT count(*)::bigint, sum(value_num)::bigint FROM facts WHERE id > 0')$$);
SELECT n = 1500 AND s = 1125750 AS format1_held_index
FROM dblink('held', 'SELECT count(*)::bigint, sum(value_num)::bigint FROM facts WHERE id > 0') AS t(n bigint, s bigint);
CALL scan_mode(false);
SELECT count(*) = 1100 AND sum(value_num) = 1045550 AS format1_live_seq FROM facts;
CALL scan_mode(true);
CALL assert_index_scan('SELECT count(*)::bigint, sum(value_num)::bigint FROM facts WHERE id > 0');
SELECT count(*) = 1100 AND sum(value_num) = 1045550 AS format1_live_index FROM facts WHERE id > 0;
SELECT dblink_exec('held', 'COMMIT');
SELECT dblink_disconnect('held');
SELECT count(*) = 1100 AND sum(value_num) = 1045550 AS format1_after_delete FROM facts WHERE id > 0;
RESET sift.enable_agg;
RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_indexonlyscan;
RESET enable_bitmapscan;

DROP TABLE facts;

-- Format 1 concurrent build: two workers, a key change while validation probes, then vacuum, maintain, reinsert and check.
SET sift.test_create_format1 = on;
CREATE TABLE facts (entity_id int, value_num int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, i FROM generate_series(1, 500) i;
SET sift.test_create_format1 = off;
ALTER TABLE facts SET (parallel_workers = 2);
ANALYZE facts;
SET sift.test_limits = 'f2_granule_rows=64';

SELECT dblink_connect('held', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('held', 'BEGIN ISOLATION LEVEL REPEATABLE READ');
SELECT n = 500 AND s = 125250 AS format1_cic_sees_all
FROM dblink('held', 'SELECT count(*)::bigint, sum(value_num)::bigint FROM facts') AS t(n bigint, s bigint);
DELETE FROM facts WHERE entity_id <= 100;

DO $$ BEGIN PERFORM pg_advisory_lock(x'51F7'::int, 21); PERFORM pg_advisory_lock(x'51F7'::int, 20); END $$;
SELECT dblink_connect('cic', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('cic', 'SET sift.async_maintenance = off; SET max_parallel_maintenance_workers = 2; SET min_parallel_table_scan_size = 0; SET sift.test_limits = ''f2_granule_rows=64''; SET sift.test_create_format1 = off; SET sift.test_build_gate = on; SET statement_timeout = ''120s''');
SELECT dblink_send_query('cic', 'CREATE UNIQUE INDEX CONCURRENTLY facts_entity ON facts USING sift_col (entity_id) WITH (track_changes = off)');
DO $$ BEGIN PERFORM wait_gate(21); END $$;

SELECT dblink_connect('open', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('open', 'UPDATE facts SET entity_id = 9000 WHERE entity_id = 200');
SELECT dblink_exec('open', 'COMMIT');
DO $$ BEGIN PERFORM pg_advisory_unlock(x'51F7'::int, 21); END $$;
DO $$ BEGIN PERFORM wait_gate(20); END $$;
SELECT dblink_exec('held', 'COMMIT');
DO $$ BEGIN PERFORM pg_advisory_unlock(x'51F7'::int, 20); END $$;
DO $$ BEGIN PERFORM finish_dblink('cic'); END $$;
SELECT workers = 2 AS format1_parallel_workers
FROM dblink('cic', $$SELECT current_setting('sift.test_col_workers')::int$$) AS t(workers int);
SELECT dblink_disconnect('cic');
SELECT dblink_disconnect('open');

SELECT dblink_disconnect('held');
SELECT indisvalid AS format1_cic_valid FROM pg_index WHERE indexrelid = 'facts_entity'::regclass;

CALL scan_mode(false);
SELECT count(*) = 400 AND sum(value_num) = 120200 AND count(*) FILTER (WHERE entity_id = 200) = 0 AND count(*) FILTER (WHERE entity_id = 9000) = 1 AS format1_cic_seq FROM facts;
CALL scan_mode(true);
CALL assert_index_scan('SELECT count(*)::bigint FROM facts WHERE entity_id > 0');
SELECT count(*) = 400 AND sum(value_num) = 120200 AND count(*) FILTER (WHERE entity_id = 200) = 0 AND count(*) FILTER (WHERE entity_id = 9000) = 1 AS format1_cic_index FROM facts WHERE entity_id > 0;

VACUUM facts;
SELECT count(*) = 400 AND sum(value_num) = 120200 AS format1_after_vacuum FROM facts WHERE entity_id > 0;
SELECT sift.maintain('facts_entity') IS NOT NULL AS format1_maintained;
SELECT count(*) = 400 AND sum(value_num) = 120200 AS format1_after_maintain FROM facts WHERE entity_id > 0;
INSERT INTO facts VALUES (1, 1);
SELECT count(*) = 401 AND sum(value_num) = 120201 AND count(*) FILTER (WHERE entity_id = 1) = 1 AS format1_reinsert FROM facts WHERE entity_id > 0;
SELECT count(*) = 0 AS format1_checked FROM sift.check('facts_entity', heapallindexed => true);
RESET sift.test_limits;
RESET sift.enable_agg;
RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_indexonlyscan;
RESET enable_bitmapscan;

DROP TABLE facts;

-- A Format 1 update chain is virtual and may be longer than a heap page holds: a concurrent rebuild keeps its live end.
SELECT
	'CALL scan_mode(false)',
	'SET sift.test_create_format1 = on',
	'CREATE TABLE facts (id int, value_num int) USING sift_table WITH (autovacuum_enabled = false)',
	'INSERT INTO facts SELECT i, i FROM generate_series(1, 128) i',
	'SET sift.test_create_format1 = off',
	'CREATE UNIQUE INDEX facts_id ON facts USING sift_col (id) WITH (track_changes = off)',
	format('DO $body$ BEGIN FOR i IN 1..%s LOOP UPDATE facts SET value_num = value_num + 1 WHERE id = 64; COMMIT; END LOOP; END $body$', n),
	'REINDEX INDEX CONCURRENTLY facts_id',
	'CREATE TEMP TABLE seq AS SELECT count(*) AS rows, count(*) FILTER (WHERE id = 64) AS id64 FROM facts WHERE id > 0',
	'CALL scan_mode(true)',
	'CALL assert_index_scan(''SELECT count(*) FROM facts WHERE id > 0'')',
	format('SELECT %s AS updates, indisvalid, seq.rows = 128 AND seq.id64 = 1 AS seq_ok, b.rows = 128 AND b.id64 = 1 AS index_ok FROM pg_index, seq, '
		'(SELECT count(*) AS rows, count(*) FILTER (WHERE id = 64 AND value_num = 64 + %s) AS id64 FROM facts WHERE id > 0) b WHERE indexrelid = ''facts_id''::regclass', n, n),
	'DROP TABLE seq, facts'
FROM (VALUES (200), (291), (320), (640)) AS cases(n) ORDER BY n \gexec
RESET sift.enable_agg;
RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_indexonlyscan;
RESET enable_bitmapscan;

DROP FUNCTION wait_gate(int);
DROP FUNCTION finish_dblink(text);
DROP PROCEDURE scan_mode(boolean), assert_index_scan(text);
DROP EXTENSION dblink;
DROP EXTENSION pg_sift;
