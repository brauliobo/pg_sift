\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET sift.test_create_format1 = off;

CREATE TABLE orders (id int PRIMARY KEY, amount bigint, label text);
INSERT INTO orders SELECT id, id, md5(id::text) FROM generate_series(1, 3000) id;
CREATE INDEX orders_col ON orders USING sift_col (id, amount, label) WITH (key_order = 'id', track_changes = 'id');
VACUUM (FREEZE) orders;
UPDATE orders SET amount = 4000 WHERE id = 42;
SELECT sift._test_f2_compact_stats(true) IS NOT NULL AS reset_stats;
VACUUM orders;
SELECT rewrite_calls = 0 AS plain_vacuum_keeps_index_deltas FROM sift._test_f2_compact_stats();
VACUUM (FREEZE) orders;
SELECT rewrite_calls > 0 AS freeze_folds_index_deltas FROM sift._test_f2_compact_stats();

CREATE TABLE items (id int PRIMARY KEY, amount bigint, label text) USING sift_table;
INSERT INTO items SELECT id, id, md5(id::text) FROM generate_series(1, 3000) id;
VACUUM (FREEZE) items;
UPDATE items SET amount = 4000 WHERE id = 42;
SELECT sift._test_f2_compact_stats(true) IS NOT NULL AS reset_stats;
VACUUM items;
SELECT rewrite_calls > 0 AS plain_vacuum_folds_table_deltas FROM sift._test_f2_compact_stats();
UPDATE items SET amount = 4001 WHERE id = 42;
SELECT sift._test_f2_compact_stats(true) IS NOT NULL AS reset_stats;
VACUUM (FREEZE) items;
SELECT rewrite_calls > 0 AS freeze_folds_table_deltas FROM sift._test_f2_compact_stats();
SELECT amount FROM items WHERE id = 42;
SELECT count(*) AS problems FROM sift.check('items', true);
DROP TABLE orders, items;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
