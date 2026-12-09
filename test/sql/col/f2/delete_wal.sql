\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION dblink;
CREATE EXTENSION pg_walinspect;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE events (ref_id int PRIMARY KEY, value_num int) USING sift_table;
CREATE FUNCTION pg_temp.events_wal_bytes(since pg_lsn) RETURNS bigint LANGUAGE sql AS $$
	SELECT sum(bytes) FROM (
		SELECT max(record_length) - sum(block_fpi_length) AS bytes
		FROM pg_get_wal_block_info(since, pg_current_wal_insert_lsn(), false)
		WHERE reldatabase = (SELECT oid FROM pg_database WHERE datname = current_database())
			AND relfilenode = pg_relation_filenode('events')
		GROUP BY start_lsn
	) records
$$;
INSERT INTO events SELECT i, i FROM generate_series(1, 20000) i;
VACUUM (FREEZE) events;
DELETE FROM events WHERE ref_id BETWEEN 1 AND 640;
VACUUM (FREEZE) events;

SELECT dblink_connect('reader', format('dbname=%L user=%L port=%L host=%L',
	current_database(), current_user, current_setting('port'), split_part(current_setting('unix_socket_directories'), ',', 1)));
SELECT dblink_exec('reader', 'BEGIN ISOLATION LEVEL REPEATABLE READ');
SELECT count(*) = 19360 AS old_rows
FROM dblink('reader', 'SELECT ref_id FROM events') AS events(ref_id int);

DELETE FROM events WHERE ref_id BETWEEN 1000 AND 1015;
DELETE FROM events WHERE ref_id BETWEEN 1016 AND 1031;
SELECT pg_current_wal_insert_lsn() AS wal_start \gset
DELETE FROM events WHERE ref_id BETWEEN 1032 AND 1159;
SELECT pg_temp.events_wal_bytes(:'wal_start') < 4096 AS delete_wal_bounded;
SELECT sum(dead_rows) = 800 AS exact_deletes FROM sift.parts('events');
SELECT count(*) = 19200 AND sum(value_num) = 199632160 AS exact_rows FROM events;
SELECT count(*) = 19360 AND sum(ref_id) = 199804880 AS old_rows_kept
FROM dblink('reader', 'SELECT ref_id FROM events') AS events(ref_id int);
SELECT dblink_exec('reader', 'COMMIT');
SELECT dblink_disconnect('reader');

SELECT pg_current_wal_insert_lsn() AS wal_start \gset
VACUUM events;
SELECT pg_temp.events_wal_bytes(:'wal_start') < 65536 AS vacuum_wal_bounded;
SELECT count(*) = 19200 AND sum(value_num) = 199632160 AS exact_rows FROM events;

TRUNCATE events;
INSERT INTO events SELECT i, i FROM generate_series(1, 48000) i;
VACUUM (FREEZE) events;
DELETE FROM events WHERE ref_id % 10 = 1;
DELETE FROM events WHERE ref_id % 10 = 2;
SELECT pg_current_wal_insert_lsn() AS wal_start \gset
DELETE FROM events WHERE ref_id BETWEEN 1000 AND 1119 AND ref_id % 10 >= 2;
SELECT pg_temp.events_wal_bytes(:'wal_start') < 4096 AS multi_page_wal_bounded;
SELECT sum(dead_rows) = 9684 AS exact_deletes FROM sift.parts('events');
SELECT count(*) = 38316 AND sum(value_num) = 921568476 AS exact_rows FROM events;

SELECT count(*) = 0 AS storage_valid FROM sift.check('events');
DROP TABLE events;
DROP EXTENSION dblink, pg_sift, pg_walinspect;
