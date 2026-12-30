\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.async_maintenance = off;
SET lock_timeout = '500ms';
SET statement_timeout = '3s';
SET work_mem = '1MB';

CREATE TABLE orders (id int PRIMARY KEY, counter_a int) USING sift_table;
CREATE TABLE facts (LIKE orders INCLUDING ALL) USING heap;
INSERT INTO orders SELECT i, i % 17 FROM generate_series(1, 4000) i;
INSERT INTO facts SELECT * FROM orders;
VACUUM FREEZE orders;
DELETE FROM orders WHERE id % 1000 = 0;
DELETE FROM facts WHERE id % 1000 = 0;
VACUUM (TRUNCATE false) orders;

CREATE FUNCTION pg_temp.same_rows() RETURNS boolean LANGUAGE sql AS $$
	SELECT NOT EXISTS (TABLE orders EXCEPT ALL TABLE facts)
	   AND NOT EXISTS (TABLE facts EXCEPT ALL TABLE orders)
$$;
SELECT pg_temp.same_rows() AS sparse_delete;

CREATE FUNCTION pg_temp.blocks(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, TIMING OFF) ' || q INTO plan;
	RETURN (plan #>> '{0,Plan,Shared Hit Blocks}')::int + (plan #>> '{0,Plan,Shared Read Blocks}')::int;
END $$;
SET enable_seqscan = off;
SELECT pg_temp.blocks('UPDATE orders SET counter_a = counter_a + 1 WHERE id = 1501') < 128 AS point_update;
UPDATE facts SET counter_a = counter_a + 1 WHERE id = 1501;
BEGIN;
SAVEPOINT facts;
UPDATE orders SET counter_a = -1 WHERE id = 1501;
ROLLBACK TO facts;
UPDATE orders SET counter_a = counter_a + 2 WHERE id = 1501;
UPDATE facts SET counter_a = counter_a + 2 WHERE id = 1501;
COMMIT;
SELECT id, counter_a FROM orders WHERE id BETWEEN 1500 AND 1502 ORDER BY id;
RESET enable_seqscan;
VACUUM FREEZE orders;
SELECT pg_temp.same_rows() AS after_freeze;

COPY orders FROM PROGRAM 'seq 4001 6048 | awk ''{ print $1 "\t" $1 % 17 }''';
INSERT INTO facts SELECT i, i % 17 FROM generate_series(4001, 6048) i;
DO $$ BEGIN
	INSERT INTO orders VALUES (6048, -1);
	RAISE EXCEPTION 'expected duplicate key';
EXCEPTION WHEN unique_violation THEN NULL;
END $$;
SELECT pg_temp.same_rows() AS copy_with_unique_index;

CREATE TABLE events (id int, tenant_id int, label text) WITH (parallel_workers = 2);
INSERT INTO events SELECT i, i % 8, md5(i::text) FROM generate_series(1, 32000) i;
VACUUM (FREEZE, ANALYZE) events;
SET min_parallel_table_scan_size = 0;
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '1MB';
CREATE UNIQUE INDEX events_idx ON events USING sift_col (tenant_id, id, label) WITH (key_order = 'tenant_id, id');
SELECT count(DISTINCT part_id) > 1 AND sum(rows) = 32000 AS partitioned_build FROM sift.parts('events_idx');
INSERT INTO events SELECT i, i % 8, md5(i::text) FROM generate_series(32001, 36096) i;
INSERT INTO events SELECT i, i % 8, md5(i::text) FROM generate_series(36097, 40192) i;
DO $$ BEGIN
	INSERT INTO events SELECT 40192, 0, md5('40192');
	RAISE EXCEPTION 'expected duplicate key';
EXCEPTION WHEN unique_violation THEN NULL;
END $$;
SELECT count(*) AS parts_before FROM sift.parts('events_idx') \gset
SELECT sift.merge('events_idx', force => true) AS batches \gset
VACUUM (TRUNCATE true) events;
SELECT count(*) <= 2 * :parts_before AS bounded_parts FROM sift.parts('events_idx');
SELECT count(*) = 0 AS index_consistent FROM sift.check('events_idx');
SELECT sum(rows) = 40192 AS indexed_rows FROM sift.parts('events_idx');
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SELECT tenant_id, count(*), sum(id) FROM events WHERE tenant_id IN (0, 7) GROUP BY tenant_id ORDER BY tenant_id;

DROP TABLE events, facts, orders;
