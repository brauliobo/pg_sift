setup
{
  CREATE EXTENSION IF NOT EXISTS pg_sift;
  SET sift.async_maintenance = off;
  CREATE TABLE orders (id int, vendor int, amount int);
  INSERT INTO orders SELECT g, g % 4, g FROM generate_series(1, 8000) g;
  CREATE INDEX orders_base ON orders USING sift_col (id, vendor, amount) WITH (key_order = 'id', preagg = 'off');
  CREATE INDEX orders_summary ON orders USING sift_preagg (vendor) INCLUDE (amount)
    WITH (granularity = 'global', refresh = 'manual');
}

teardown { DROP TABLE orders; }

session reader
step r_warm { VACUUM (FREEZE, ANALYZE) orders; }
step r_begin { SET sift.agg_force = on; BEGIN ISOLATION LEVEL REPEATABLE READ; }
step r_read { SELECT vendor, sum(amount), count(*) FROM orders GROUP BY vendor ORDER BY vendor; }
step r_after { SELECT vendor, sum(amount), count(*) FROM orders GROUP BY vendor ORDER BY vendor; }
step r_commit { COMMIT; }
step r_latest { SELECT vendor, sum(amount), count(*) FROM orders GROUP BY vendor ORDER BY vendor; }

session writer
step w_write { UPDATE orders SET amount = 20000 WHERE id = 1; DELETE FROM orders WHERE id = 5; }
step w_refresh { SELECT busy FROM sift.maintain('orders_summary'); }

permutation r_warm r_begin r_read w_write w_refresh r_after r_commit r_latest
