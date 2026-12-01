\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;

CREATE TABLE events (value_num int);
CREATE INDEX events_idx ON events USING sift_store_test (value_num);
SELECT sift._test_f2_init('events_idx');
CREATE TEMP TABLE facts AS
SELECT (sift._test_f2_alloc('events_idx', 1)).start AS ref_id FROM generate_series(1, 48);
SELECT count(sift._test_f2_release('events_idx', ref_id, 1, 'none')) = 48 AS released FROM facts;

SELECT pg_current_wal_insert_lsn() AS wal_start \gset
SELECT (sift._test_f2_alloc('events_idx', 1)).start = (SELECT min(ref_id) FROM facts) AS lowest_block_reused;
SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'wal_start') < 3072 AS reclaim_wal_bounded;
SELECT sift._test_f2_check('events_idx') LIKE 'parts=0 quarantined=16/16 %' AS remaining_queue_checked;

-- Recycling an empty slab must not drop below reserve and spin against a full class list page.
CREATE TABLE orders (value_num int);
CREATE INDEX orders_idx ON orders USING sift_store_test (value_num);
SELECT sift._test_f2_init('orders_idx');
SELECT sift._test_f2_meta_alloc('orders_idx') > 0 AS first_slab_ready;
CREATE TEMP TABLE hold (blk bigint, sz int);
DO $$
DECLARE
    i int;
    b bigint;
BEGIN
    FOR i IN 1..508 LOOP
        SELECT (sift._test_f2_alloc('orders_idx', 16)).start INTO b;
        INSERT INTO hold VALUES (b, 16);
        PERFORM sift._test_f2_alloc('orders_idx', 1);
    END LOOP;
    FOREACH i IN ARRAY ARRAY[1, 2, 4, 8, 64] LOOP
        SELECT (sift._test_f2_alloc('orders_idx', i)).start INTO b;
        INSERT INTO hold VALUES (b, i);
        PERFORM sift._test_f2_alloc('orders_idx', 1);
    END LOOP;
    FOR b, i IN SELECT blk, sz FROM hold LOOP
        PERFORM sift._test_f2_release('orders_idx', b, i, 'none');
    END LOOP;
    PERFORM sift._test_f2_reclaim('orders_idx');
    FOR i IN 1..64 LOOP
        EXIT WHEN sift._test_f2_fsm('orders_idx') LIKE '%meta_free=16/32';
        PERFORM sift._test_f2_meta_alloc('orders_idx');
    END LOOP;
    PERFORM sift._test_f2_alloc('orders_idx', 33);
    PERFORM sift._test_f2_meta_alloc('orders_idx');
END $$;
SELECT sift._test_f2_fsm('orders_idx') LIKE '%c4=508 %meta_free=16/32' AS full_head_empty_slab;
SELECT pg_current_wal_insert_lsn() AS recycle_wal_start \gset
SELECT sift._test_f2_reclaim('orders_idx') = 0 AS recycle_noop;
SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'recycle_wal_start') < 4096 AS recycle_wal_bounded;
SELECT sift._test_f2_check('orders_idx') LIKE 'parts=0 quarantined=0/0 %' AS recycle_checked;

DROP TABLE hold, orders, facts, events;
DROP EXTENSION pg_sift_test, pg_sift;
