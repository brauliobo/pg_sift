\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
CREATE EXTENSION pg_sift;
CREATE EXTENSION dblink;
CREATE TABLE orders (ref_id int PRIMARY KEY, value_num int) USING sift_table;
INSERT INTO orders SELECT i,i FROM generate_series(1,20000) i;
VACUUM (FREEZE) orders;
SELECT format('dbname=%L user=%L port=%L host=%L',
	current_database(), current_user, current_setting('port'), split_part(current_setting('unix_socket_directories'), ',', 1)) AS conn \gset
SELECT dblink_connect('first_reader', :'conn'), dblink_connect('next_reader', :'conn');
SELECT dblink_exec('first_reader', 'BEGIN ISOLATION LEVEL REPEATABLE READ');
SELECT total = 20000 AS first_view FROM dblink('first_reader', 'SELECT count(*) FROM orders') AS orders(total bigint);
UPDATE orders SET ref_id = ref_id + 20000 WHERE ref_id BETWEEN 1 AND 1500;
SELECT dblink_exec('next_reader', 'BEGIN ISOLATION LEVEL REPEATABLE READ');
SELECT total = 230010000 AS next_view FROM dblink('next_reader', 'SELECT sum(ref_id) FROM orders') AS orders(total bigint);
UPDATE orders SET ref_id = ref_id + 20000 WHERE ref_id BETWEEN 1501 AND 3000;
SELECT dblink_exec('first_reader', 'COMMIT');
SELECT dblink_disconnect('first_reader');
SELECT pg_current_wal_insert_lsn() AS wal_start \gset
DELETE FROM orders WHERE ref_id BETWEEN 3101 AND 3164;
SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'wal_start') < 4096 AS pending_wal_bounded;
SELECT count(*) = 19936 AND sum(ref_id) = 259809520 AND sum(value_num) = 199809520 AS exact_rows FROM orders;
SELECT total = 20000 AND value_num = 230010000 AS next_view_kept
FROM dblink('next_reader', 'SELECT count(*), sum(ref_id) FROM orders') AS orders(total bigint, value_num bigint);
SELECT dblink_exec('next_reader', 'COMMIT');
SELECT dblink_disconnect('next_reader');
SELECT pg_current_wal_insert_lsn() AS wal_start \gset
VACUUM orders;
SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'wal_start') < 786432 AS reclaim_wal_bounded;
SELECT count(*) = 19936 AND sum(ref_id) = 259809520 AND sum(value_num) = 199809520 AS exact_rows FROM orders;
SELECT count(*) = 0 AS storage_valid FROM sift.check('orders');
DROP TABLE orders;
DROP EXTENSION dblink, pg_sift;
