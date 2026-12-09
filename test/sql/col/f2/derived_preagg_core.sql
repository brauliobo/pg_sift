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
\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
\ir test/common/sql/col/f2/derived.sql
CREATE SCHEMA derived_preagg_core;
SET search_path = derived_preagg_core, public;

CREATE TABLE orders (id int, tenant_id int, event_time timestamp, amount int, score float8, customer_id int, archived_at date, active bool)
	WITH (autovacuum_enabled = off);
CREATE INDEX orders_col ON orders USING sift_col (id, tenant_id, event_time, amount, score, customer_id, archived_at, active)
	WITH (key_order = 'id');
CREATE INDEX orders_basic ON orders USING sift_col (id, tenant_id, event_time, amount, score, customer_id, archived_at, active)
	WITH (key_order = 'id', preagg = 'basic');
SELECT $load$INSERT INTO orders
SELECT i, i %% 4, TIMESTAMP '2025-01-01' + (i %% 49) * INTERVAL '1 day',
	CASE WHEN i %% 13 <> 0 THEN i %% 97 - 48 END,
	CASE i %% 3 WHEN 0 THEN 1e10 WHEN 1 THEN -1e10 ELSE (i %% 17) * 0.125 END,
	CASE WHEN i %% 17 <> 0 THEN i %% 113 END,
	CASE WHEN i %% 7 = 0 THEN DATE '2025-03-01' END, i %% 3 = 0
FROM generate_series(%s, %s) i$load$ AS load \gset
SELECT format(:'load', 12501, 16596) \gexec
SELECT sift.promote('orders_col'), sift.promote('orders_basic') \g /dev/null
VACUUM (FREEZE, ANALYZE) orders;

SELECT 'basic is default', base.bytes > 0 AND base.bytes = explicit.bytes
FROM (SELECT sum(preagg_bytes) AS bytes FROM sift.parts('orders_col') WHERE kind = 'immutable') base
CROSS JOIN (SELECT sum(preagg_bytes) AS bytes FROM sift.parts('orders_basic') WHERE kind = 'immutable') explicit;
DROP INDEX orders_basic;
SELECT format(:'load', 1, 12500) \gexec
ANALYZE orders;
CREATE INDEX orders_part ON orders USING sift_preagg (tenant_id) INCLUDE (amount)
	WITH (granularity = 'part');
CREATE INDEX orders_granule ON orders USING sift_preagg (date_trunc('day', event_time), tenant_id)
	WITH (granularity = 'granule', measures = 'count(*), count(*) FILTER (WHERE active), count(DISTINCT customer_id), sum(score)')
	WHERE archived_at IS NULL;
CREATE INDEX orders_global ON orders USING sift_preagg (date_trunc('month', event_time), tenant_id)
	WITH (granularity = 'global', measures = 'count(*), sum(amount), min(amount), max(amount), avg(amount)',
		sketches = 'hll(customer_id), kll(amount)');

SELECT $$SELECT tenant_id, count(*), count(amount), sum(amount), avg(amount), min(amount), max(amount)
	FROM orders GROUP BY tenant_id$$ AS part_q,
	$$SELECT date_trunc('day', event_time), tenant_id, count(*), count(*) FILTER (WHERE active),
		count(DISTINCT customer_id), sum(score) FROM orders WHERE archived_at IS NULL GROUP BY 1, 2$$ AS granule_q,
	$$SELECT date_trunc('month', event_time), tenant_id, count(*), sum(amount), min(amount), max(amount), avg(amount)
	FROM orders GROUP BY 1, 2$$ AS global_q,
	$$SELECT date_trunc('month', event_time), tenant_id, sift.approx_count_distinct(customer_id)
	FROM orders GROUP BY 1, 2$$ AS hll_q \gset

SELECT split_part(q.idx, '_', 2), pg_temp.derived_same(q.sql), pg_temp.derived_uses(pg_temp.derived_plan(q.sql), q.idx)
FROM (VALUES (1, 'orders_part', :'part_q'), (2, 'orders_granule', :'granule_q'),
	(3, 'orders_global', :'global_q')) q(ord, idx, sql) ORDER BY ord;
SELECT 'HLL', pg_temp.derived_same(:'hll_q'), pg_temp.derived_uses(pg_temp.derived_plan(:'hll_q'), 'orders_global');
SELECT 'KLL bounds',
	sift.approx_percentile('orders_global', 'amount', 0) = min(amount),
	sift.approx_percentile('orders_global', 'amount', 1) = max(amount),
	abs(sift.approx_percentile('orders_global', 'amount', 0.5) - percentile_disc(0.5) WITHIN GROUP (ORDER BY amount)) <= 3
FROM orders;
SELECT 'build integrity', count(*) >= 2 AND pg_temp.derived_clean('orders_col', 'orders_part', 'orders_granule', 'orders_global')
FROM sift.parts('orders_col') WHERE kind = 'immutable';

DELETE FROM orders WHERE id = 7;
UPDATE orders SET amount = -150, score = 17.25, archived_at = NULL WHERE id = 14;
SELECT 'sparse overlay', pg_temp.derived_same(:'part_q'), pg_temp.derived_same(:'granule_q'), pg_temp.derived_same(:'global_q'),
	pg_temp.derived_uses(pg_temp.derived_plan(:'part_q'), 'orders_part');

DELETE FROM orders WHERE id % 8 <> 0;
UPDATE orders SET archived_at = DATE '2025-03-02' WHERE id % 32 = 0;
SELECT 'dense overlay', pg_temp.derived_same(:'part_q'), pg_temp.derived_same(:'granule_q'), pg_temp.derived_same(:'global_q'),
	pg_temp.derived_clean('orders_col', 'orders_part', 'orders_granule', 'orders_global');
DROP INDEX orders_part, orders_granule, orders_global;
ALTER INDEX orders_col SET (preagg = 'off');
REINDEX INDEX orders_col;
SELECT 'off has no summaries', count(*) > 0 AND coalesce(sum(preagg_bytes), 0) = 0, pg_temp.derived_same(:'part_q')
FROM sift.parts('orders_col') WHERE kind = 'immutable';
ALTER INDEX orders_col SET (preagg = 'cube(tenant_id: amount)');
REINDEX INDEX orders_col;
SELECT 'monolith cube', sum(preagg_bytes) > 0, pg_temp.derived_same(:'part_q'), pg_temp.derived_clean('orders_col')
FROM sift.parts('orders_col') WHERE kind = 'immutable';
CREATE TABLE items (id int, kind int, score float8) WITH (autovacuum_enabled = off);
INSERT INTO items SELECT i, i / 3000,
	CASE i % 3 WHEN 0 THEN 1e16 WHEN 1 THEN 0.125 ELSE -1e16 END
FROM generate_series(0, 8999) i;
VACUUM (FREEZE, ANALYZE) items;
CREATE INDEX items_col ON items USING sift_col (id, kind, score) WITH (key_order = 'id', preagg = 'off');
CREATE INDEX items_pa ON items USING sift_preagg (kind)
	WITH (granularity = 'global', measures = 'sum(score)');
SELECT $$SELECT kind, sum(score) AS score FROM items GROUP BY kind$$ AS float_q \gset
SELECT 'compensated sum', count(*) = 3 AND bool_and(score = 125),
	pg_temp.derived_uses(pg_temp.derived_plan(:'float_q'), 'items_pa'), pg_temp.derived_clean('items_col', 'items_pa')
FROM (:float_q) sums;
DROP TABLE orders, items;
DROP SCHEMA derived_preagg_core;
DROP EXTENSION pg_sift;
