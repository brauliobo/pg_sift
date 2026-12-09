\pset format unaligned
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE orders (id int, vendor int, amount int, active bool, ordered_at timestamp);
INSERT INTO orders
SELECT g, g % 5, CASE WHEN g % 11 <> 0 THEN g % 41 END, g % 3 = 0,
       timestamp '2025-01-01' + g * interval '1 hour'
FROM generate_series(1, 24000) g;
CREATE INDEX orders_base ON orders USING sift_col (id, vendor, amount, active, ordered_at)
WITH (key_order = 'id', preagg = 'off');
VACUUM (FREEZE, ANALYZE) orders;

CREATE FUNCTION order_summary(q text, OUT parity bool, OUT stored bool, OUT global_rollups bigint, OUT delta_parts bigint)
LANGUAGE plpgsql AS $$
DECLARE
	native text;
	accel text;
	plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	stored := coalesce((jsonb_path_query_first(plan, '$.**."Answered From Stored Aggregates"') #>> '{}')::bigint > 0, false);
	global_rollups := coalesce((jsonb_path_query_first(plan, '$.**."Global Rollups Used"') #>> '{}')::bigint, 0);
	delta_parts := coalesce((jsonb_path_query_first(plan, '$.**."Unmerged Delta Parts"') #>> '{}')::bigint, 0);
	EXECUTE 'SELECT string_agg(t::text, E''\n'' ORDER BY t::text) FROM (' || q || ') t' INTO accel;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT string_agg(t::text, E''\n'' ORDER BY t::text) FROM (' || q || ') t' INTO native;
	SET LOCAL sift.enable_agg = on;
	parity := accel IS NOT DISTINCT FROM native;
END $$;

SELECT parity FROM order_summary('SELECT vendor, sum(amount) FROM orders GROUP BY vendor');
SELECT amount FROM orders ORDER BY amount DESC NULLS LAST LIMIT 1;
CREATE TABLE vendor_groups (vendor int, group_id int, PRIMARY KEY (group_id, vendor));
INSERT INTO vendor_groups SELECT g, g % 2 FROM generate_series(0, 4) g;
ANALYZE vendor_groups;
SELECT vendor, sum(amount) FROM orders JOIN vendor_groups USING (vendor) WHERE group_id = 1 GROUP BY vendor ORDER BY vendor;
SELECT bool_or(ddl LIKE 'CREATE INDEX ON % USING sift_preagg (vendor)%') AS recommends_preagg,
       bool_or(ddl LIKE 'CREATE INDEX ON % USING sift_proj (amount DESC NULLS LAST)%') AS recommends_proj,
       bool_or(ddl LIKE 'CREATE INDEX ON % USING sift_scope (vendor)%') AS recommends_scope
FROM sift.suggest_indexes();
DROP TABLE vendor_groups;

CREATE INDEX orders_part ON orders USING sift_preagg (vendor) INCLUDE (amount);
SELECT relation, state, live_rows FROM sift.status('orders_part');
SELECT * FROM order_summary('SELECT vendor, count(*), count(amount), sum(amount), avg(amount), min(amount), max(amount) FROM orders GROUP BY vendor');
SELECT count(*) AS problems FROM sift.check('orders_part');
DROP INDEX orders_part;

CREATE INDEX orders_granule ON orders USING sift_preagg (vendor)
WITH (granularity = 'granule', measures = 'count(*), sum(amount), count(DISTINCT amount), count(*) FILTER (WHERE active)');
SELECT * FROM order_summary('SELECT vendor, sum(amount), count(DISTINCT amount) FROM orders GROUP BY vendor');
SELECT * FROM order_summary('SELECT vendor, sum(amount), count(*) FILTER (WHERE active) FROM orders GROUP BY vendor');
DROP INDEX orders_granule;

CREATE INDEX orders_active ON orders USING sift_preagg (vendor) INCLUDE (amount) WHERE active;
SELECT * FROM order_summary('SELECT vendor, count(*), sum(amount) FROM orders WHERE active GROUP BY vendor');
SELECT parity FROM order_summary('SELECT vendor, count(*), sum(amount) FROM orders WHERE active AND amount > 20 GROUP BY vendor');

CREATE INDEX orders_global ON orders USING sift_preagg (vendor, date_trunc('month', ordered_at))
WITH (granularity = 'global', measures = 'count(*), sum(amount), count(DISTINCT amount)', sketches = 'hll(id), kll(amount)');
SELECT * FROM order_summary($q$SELECT vendor, date_trunc('month', ordered_at), count(DISTINCT amount), sum(amount)
	FROM orders GROUP BY 1, 2$q$);
SELECT * FROM order_summary('SELECT vendor, sift.approx_count_distinct(id) FROM orders GROUP BY vendor');
SELECT pg_stat_reset_single_table_counters('orders_global'::regclass);
SELECT sift.approx_percentile('orders_global', 'amount', 0.5) BETWEEN 19 AND 21 AS kll_median;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_get_numscans('orders_global'::regclass) > 0 AS read_kll;
INSERT INTO orders VALUES (30000, 1, 12, true, '2025-10-01');
DELETE FROM orders WHERE id = 3;
SELECT parity FROM order_summary('SELECT vendor, sum(amount) FROM orders GROUP BY vendor');
SELECT count(*) AS problems FROM sift.check('orders_global');
DROP INDEX orders_global;
VACUUM (FREEZE, ANALYZE) orders;

CREATE INDEX orders_next ON orders USING sift_col (id, vendor, amount, active, ordered_at) WITH (preagg = 'off');
DROP INDEX orders_base;
SELECT refobjid::regclass FROM pg_depend WHERE objid = 'orders_active'::regclass AND deptype = 'n'
  AND refobjid = 'orders_next'::regclass;
SELECT busy FROM sift.maintain('orders_active');
SELECT parity FROM order_summary('SELECT vendor, count(*), sum(amount) FROM orders WHERE active GROUP BY vendor');

CREATE TABLE events (vendor int, amount int) USING sift_table;
INSERT INTO events SELECT vendor, amount FROM orders;
VACUUM (FREEZE, ANALYZE) events;
CREATE INDEX CONCURRENTLY events_summary ON events USING sift_preagg (vendor) INCLUDE (amount)
WITH (populate = 'async', granularity = 'global', refresh = 'manual');
SELECT state FROM sift.status('events_summary');
SELECT busy FROM sift.maintain('events_summary');
SELECT * FROM order_summary('SELECT vendor, count(*), sum(amount) FROM events GROUP BY vendor');
INSERT INTO events SELECT g % 5, g % 41 FROM generate_series(1, 16000) g;
VACUUM (FREEZE, ANALYZE) events;
SELECT * FROM order_summary('SELECT vendor, count(*), sum(amount) FROM events GROUP BY vendor');
SELECT count(*) AS problems FROM sift.check('events_summary');

DROP FUNCTION order_summary(text);
DROP TABLE events, orders;
DROP EXTENSION pg_sift;
