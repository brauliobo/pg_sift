-- A concurrent unique index on a promoted format 2 sift_table, and a format 2 unique index on a format 1 sift_table.
-- The validation of the concurrent index reads row state. The format 1 build keeps the heap read of a row that ended.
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
SELECT dblink_exec('cic', 'SET sift.async_maintenance = off; SET max_parallel_maintenance_workers = 0; SET sift.test_build_gate = on; SET statement_timeout = ''120s''');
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
SET sift.enable_agg = off;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = on;
DO $$
DECLARE plan text := ''; l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) SELECT count(*)::bigint, sum(value_num)::bigint FROM facts WHERE id > 0' LOOP
		plan := plan || l || E'\n';
	END LOOP;
	IF plan !~ 'Bitmap Index Scan' THEN
		RAISE EXCEPTION 'expected a bitmap index scan, got:%', E'\n' || plan;
	END IF;
END $$;
SELECT count(*) = 1998 AND sum(value_num) = 2000998 AS bitmap_matches FROM facts WHERE id > 0;
SET enable_seqscan = on;
SET enable_bitmapscan = off;
SELECT count(*) = 1998 AND sum(value_num) = 2000998 AS seq_matches FROM facts;
RESET sift.enable_agg;
RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_indexonlyscan;
RESET enable_bitmapscan;

DROP TABLE facts;

-- Format 1 keeps the build that reads a heap row. The unique index is format 2 once the setting is off.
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
SELECT dblink_exec('held', 'COMMIT');
SELECT dblink_disconnect('held');
SET sift.enable_agg = off;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = on;
SELECT count(*) = 1100 AND sum(value_num) = 1045550 AS format1_after_delete FROM facts WHERE id > 0;
RESET sift.enable_agg;
RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_indexonlyscan;
RESET enable_bitmapscan;

DROP TABLE facts;
DROP FUNCTION wait_gate(int);
DROP FUNCTION finish_dblink(text);
DROP EXTENSION dblink;
DROP EXTENSION pg_sift;
