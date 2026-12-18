\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
\ir test/common/sql/col/f2/derived.sql
CREATE EXTENSION pg_sift_test;
SET sift.test_create_format1 = off;
-- a projection builds in parallel over the parts of its base: a small base that still splits into several key ranges
SET sift.test_limits = 'f2_granule_rows=1024,par_range_granules=1';
SET enable_sort = off;

CREATE TABLE events (id int, amount int, flag int, units int, payload jsonb)
	WITH (parallel_workers = 2);
INSERT INTO events
SELECT i, i % 73, i % 3, i % 97, jsonb_build_object('body', (
	SELECT string_agg(md5(i::text || ':' || j::text), '' ORDER BY j) FROM generate_series(1, 64) j
), 'items', jsonb_build_array(jsonb_build_object('tag', i % 7)))
FROM generate_series(1, 16002) i;
VACUUM (FREEZE, ANALYZE) events;
SET max_parallel_maintenance_workers = 2;
CREATE INDEX events_col ON events USING sift_col (id, amount, flag, units, payload)
	WITH (key_order = 'id', paths = 'payload.body text, payload.items[]{tag int4}', preagg = 'off');
SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot() \g /dev/null
SELECT idx_blks_read + idx_blks_hit AS before_blks
FROM pg_statio_user_indexes WHERE indexrelid = 'events_col'::regclass \gset
CREATE INDEX events_proj ON events USING sift_proj (amount DESC NULLS LAST, id) INCLUDE (units)
	WHERE flag = 1;
SELECT 'parallel build', partitions > 1, workers_launched >= 1, ambuild_temp_bytes <= 8192
FROM sift._test_build_stats();
SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot() \g /dev/null
SELECT 'base block budget', idx_blks_read + idx_blks_hit - :before_blks > 0,
	4 * (idx_blks_read + idx_blks_hit - :before_blks) <= pg_relation_size(indexrelid) / current_setting('block_size')::int
FROM pg_statio_user_indexes WHERE indexrelid = 'events_col'::regclass;
SELECT 'predicate-only column', live_rows = 5334 FROM sift.status('events_proj');
SELECT $$SELECT id, amount, units FROM events WHERE flag = 1
	ORDER BY amount DESC NULLS LAST, id LIMIT 64$$ AS events_q \gset
SELECT 'heap parity', pg_temp.derived_same(:'events_q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'events_q', false), 'events_proj');

CREATE TABLE facts (duration interval, id int, amount int);
INSERT INTO facts
SELECT CASE WHEN i <= 3000 THEN interval '1 mon 1 day 2 hours' ELSE interval '1 mon 1 day' END, i, i % 73
FROM generate_series(1, 6000) i;
VACUUM (FREEZE, ANALYZE) facts;
CREATE INDEX facts_col ON facts USING sift_col (id, amount, duration) WITH (key_order = 'id', preagg = 'off');
CREATE INDEX facts_proj ON facts USING sift_proj (amount, id) WITH (include = 'explicit')
	WHERE duration > interval '1 mon 1 day 1 hour';
SELECT 'interval predicate', live_rows FROM sift.status('facts_proj');
SELECT $$SELECT id, amount FROM facts WHERE duration > interval '1 mon 1 day 1 hour'
	ORDER BY amount, id$$ AS facts_q \gset
SELECT 'interval parity', pg_temp.derived_same(:'facts_q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'facts_q', false), 'facts_proj');

CREATE TABLE orders (id int, discarded text, amount int) USING sift_table;
INSERT INTO orders SELECT i, md5(i::text), i % 73 FROM generate_series(1, 4000) i;
VACUUM (FREEZE, ANALYZE) orders;
ALTER TABLE orders DROP COLUMN discarded;
ALTER TABLE orders ADD COLUMN flag int DEFAULT 1;
INSERT INTO orders (id, amount, flag) SELECT i, i % 73, 0 FROM generate_series(4001, 8000) i;
VACUUM (FREEZE, ANALYZE) orders;
CREATE INDEX orders_proj ON orders USING sift_proj (amount DESC NULLS LAST, id)
	WITH (include = 'explicit') WHERE flag = 1;
SELECT 'remapped predicate', live_rows = 4000 FROM sift.status('orders_proj');
SELECT $$SELECT id, amount FROM orders WHERE flag = 1
	ORDER BY amount DESC NULLS LAST, id LIMIT 64$$ AS orders_q \gset
SELECT 'table parity', pg_temp.derived_same(:'orders_q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'orders_q', false), 'orders_proj');
SELECT 'facts_proj'::regclass::oid AS old_projection \gset
SET sift.async_maintenance = on;
REINDEX INDEX CONCURRENTLY facts_proj;
SET sift.async_maintenance = off;
SELECT 'concurrent reindex', 'facts_proj'::regclass::oid <> :old_projection, state = 'ready' AND live_rows = 3000
FROM sift.status('facts_proj');
SELECT 'integrity', NOT EXISTS (SELECT FROM sift.check());
DROP TABLE events, facts, orders;
DROP EXTENSION pg_sift_test;
