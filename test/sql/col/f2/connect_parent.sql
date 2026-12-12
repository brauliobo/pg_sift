-- A child can connect to a parent whose track_changes is off, and REINDEX CONCURRENTLY of a Format 1 parent keeps that connection active.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.test_create_format1 = off;

CREATE TABLE items (id int PRIMARY KEY, score int);
INSERT INTO items VALUES (1, 10), (2, 20);
CREATE INDEX items_col ON items USING sift_col (id, score) WITH (track_changes = 'off');
CREATE TABLE events (id int PRIMARY KEY, item_id int, score int);
INSERT INTO events VALUES (1, 1, 10), (2, 2, 20);
CREATE INDEX events_col ON events USING sift_col (id, item_id, score) WITH (connect = 'item_id -> items(id)');
SELECT o AS track FROM pg_class c, unnest(c.reloptions) o WHERE c.relname = 'items_col' AND o LIKE 'track_changes=%';
SELECT count(*) > 0 AS triggers FROM pg_trigger WHERE tgrelid = 'items'::regclass AND tgfoid = 'sift.col_track_old_rows'::regproc;
SELECT stamp FROM sift.col_connection_state('items_col');

CREATE TABLE products (id int PRIMARY KEY, price int);
INSERT INTO products VALUES (1, 10), (2, 20);
CREATE INDEX products_col ON products USING sift_col (price);
CREATE INDEX events_products ON events USING sift_col (item_id) WITH (connect = 'item_id -> products(id)');
REINDEX INDEX events_products;
ALTER TABLE products RENAME COLUMN id TO product_id;
DO $$
BEGIN
  ALTER TABLE products DROP CONSTRAINT products_pkey;
  RAISE EXCEPTION 'connection lost its journal key';
EXCEPTION WHEN dependent_objects_still_exist THEN NULL;
END $$;
COPY (SELECT sum(price) FROM products JOIN events ON product_id = item_id) TO STDOUT;
ALTER INDEX events_products RESET (connect);
ALTER TABLE products DROP CONSTRAINT products_pkey;
DROP TABLE products;

SET sift.test_create_format1 = on;
CREATE TABLE orders (id int PRIMARY KEY, n int);
INSERT INTO orders SELECT i, i FROM generate_series(1, 200) i;
CREATE INDEX orders_col ON orders USING sift_col (id, n) WITH (track_changes = 'id');
CREATE TABLE events_b (id int PRIMARY KEY, order_id int, score int);
INSERT INTO events_b SELECT i, 1 + i % 200, i FROM generate_series(1, 400) i;
CREATE INDEX events_b_col ON events_b USING sift_col (id, order_id, score) WITH (connect = 'order_id -> orders(id)', track_changes = 'id');
SELECT format_major AS parent_format FROM sift.status('orders_col');
SET sift.test_create_format1 = off;
REINDEX INDEX CONCURRENTLY orders_col;
VACUUM orders;
SELECT format_major AS parent_format FROM sift.status('orders_col');
SELECT stamp FROM sift.col_connection_state('orders_col');

DROP TABLE events, events_b, items, orders;
DROP EXTENSION pg_sift;
