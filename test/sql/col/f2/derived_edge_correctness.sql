\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET sift.agg_force = on;

CREATE SCHEMA derived_edge;
SET search_path = derived_edge, public;

CREATE TABLE orders (id int PRIMARY KEY, kind int, amount int, archived_at date, note text)
  USING sift_table WITH (autovacuum_enabled = off);
SELECT sift.table_set_option('orders', 'key_order', 'id'), sift.table_set_option('orders', 'preagg', 'off') \g /dev/null
INSERT INTO orders
SELECT i, i % 4, i, CASE WHEN i <= 128 THEN DATE '2025-01-01' END, 'open'
FROM generate_series(1, 2048) i;
VACUUM (FREEZE, ANALYZE) orders;
CREATE INDEX orders_partial ON orders USING sift_preagg (kind) INCLUDE (amount)
  WITH (granularity = 'part') WHERE archived_at IS NULL;
CREATE INDEX orders_empty ON orders USING sift_preagg (kind) INCLUDE (amount)
  WITH (granularity = 'global') WHERE note IS NULL;
SELECT 'partial payload', EXISTS (SELECT FROM sift.parts('orders_partial')),
       pg_temp.derived_same('SELECT kind, sum(amount) FROM orders WHERE archived_at IS NULL GROUP BY kind');
SELECT 'empty payload', EXISTS (SELECT FROM sift.parts('orders_empty')),
       pg_temp.derived_same('SELECT count(*) FROM orders WHERE note IS NULL'),
       pg_temp.derived_clean('orders_partial', 'orders_empty');
DROP INDEX orders_partial, orders_empty;

CREATE INDEX orders_rollup ON orders USING sift_preagg (kind) WITH (measures = 'sum(amount)', granularity = 'global');
SELECT 'SELECT kind, sum(amount) FROM orders GROUP BY kind' AS rollup \gset
CREATE FUNCTION pg_temp.global_used(q text) RETURNS int LANGUAGE sql AS $$
  SELECT coalesce((jsonb_path_query_first(pg_temp.derived_plan(q), '$.**."Global Rollups Used"') #>> '{}')::int, 0)
$$;
SELECT 'global', pg_temp.derived_same(:'rollup'), pg_temp.global_used(:'rollup');
SELECT ctid AS note_tid FROM orders WHERE id = 129 \gset
SELECT ctid AS amount_tid FROM orders WHERE id = 130 \gset
UPDATE orders SET note = 'shipped' WHERE id = 129;
SELECT 'unrelated delta', ctid = :'note_tid'::tid, pg_temp.derived_same(:'rollup'), pg_temp.global_used(:'rollup')
FROM orders WHERE id = 129;
UPDATE orders SET amount = -1 WHERE id = 130;
SELECT 'measure delta', ctid = :'amount_tid'::tid, pg_temp.derived_same(:'rollup'), 1 - pg_temp.global_used(:'rollup')
FROM orders WHERE id = 130;
SELECT 'measure refresh', NOT busy FROM sift.maintain('orders_rollup');
SELECT 'refreshed delta', pg_temp.derived_same(:'rollup'), NOT EXISTS (SELECT FROM sift.parts('orders_rollup'));
SELECT 'residual predicate', pg_temp.derived_same(
  'SELECT kind, sum(amount) FROM orders WHERE amount < 100 GROUP BY kind');
VACUUM (FREEZE, ANALYZE) orders;
SELECT 'folded refresh', NOT busy FROM sift.maintain('orders_rollup');
SELECT 'folded delta', pg_temp.derived_same(:'rollup'), pg_temp.global_used(:'rollup');

CREATE TABLE members (member_id int NOT NULL, tenant_id int NOT NULL);
CREATE UNIQUE INDEX members_key ON members (tenant_id, member_id);
CREATE INDEX members_journal ON members USING sift_col (tenant_id, member_id) WITH (track_changes = 'ctid');
INSERT INTO members SELECT i, i % 2 FROM generate_series(0, 7) i;

CREATE TABLE events (id int PRIMARY KEY, member_id int, event_date date, kind int, amount int, archived_at date, note text)
  USING sift_table WITH (autovacuum_enabled = off);
SELECT sift.table_set_option('events', 'key_order', 'id'), sift.table_set_option('events', 'preagg', 'off') \g /dev/null
INSERT INTO events SELECT i, i % 8, DATE '2025-01-01' + i, i % 3, i, NULL::date, 'open'
FROM generate_series(1, 2048) i;
VACUUM (FREEZE, ANALYZE) events, members;
SELECT ctid AS original FROM events WHERE id = 2 \gset
UPDATE events SET amount = -1, note = 'closed' WHERE id = 2;
SELECT 'pre-existing delta', ctid = :'original'::tid FROM events WHERE id = 2;
CREATE INDEX events_scope ON events USING sift_scope (member_id, event_date)
  WITH (pairs = 'members(member_id, tenant_id) using members_key', dims = 'kind', measures = 'amount', ring_cols = 'id')
  WHERE archived_at IS NULL;
SELECT $$SELECT kind, sum(amount), count(*) FROM events WHERE archived_at IS NULL AND
  member_id IN (SELECT member_id FROM members WHERE tenant_id = 0) GROUP BY kind$$ AS scoped \gset
SELECT 'scope built', state, pg_temp.derived_same(:'scoped'), pg_temp.derived_uses(pg_temp.derived_plan(:'scoped'), 'events_scope')
FROM sift.status('events_scope');
SELECT ctid AS before FROM events WHERE id = 2 \gset
UPDATE events SET note = 'open' WHERE id = 2;
SELECT 'unrelated scope delta', ctid = :'before'::tid, pg_temp.derived_same(:'scoped'),
       pg_temp.derived_uses(pg_temp.derived_plan(:'scoped'), 'events_scope') FROM events WHERE id = 2;
UPDATE events SET archived_at = DATE '2025-01-01' WHERE id = 2;
SELECT 'predicate update', ctid <> :'before'::tid, pg_temp.derived_same(:'scoped') FROM events WHERE id = 2;
UPDATE members SET tenant_id = 1 WHERE member_id = 2;
SELECT 'scope refresh', NOT busy FROM sift.maintain('events_scope');
SELECT 'scope parity', pg_temp.derived_same(:'scoped');
SELECT 'check', pg_temp.derived_clean('orders', 'orders_rollup', 'events', 'events_scope');
ALTER TABLE events DROP COLUMN kind;
UPDATE events SET note = 'closed' WHERE id = 2;
SELECT 'scope column dropped', note = 'closed' FROM events WHERE id = 2;
DROP SCHEMA derived_edge CASCADE;
CREATE SCHEMA derived_flush_requests;
SET search_path = derived_flush_requests, public;
SET sift.test_limits = 'f2_granule_rows=64';
SET maintenance_work_mem = '2MB';
SET sift.agg_force = on;

CREATE FUNCTION pg_temp.same_rows(q text) RETURNS boolean
LANGUAGE plpgsql SET sift.enable_agg = on SET sift.enable_scan = on AS $$
DECLARE same boolean;
BEGIN
  EXECUTE 'CREATE TEMP TABLE got ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  EXECUTE format('SELECT NOT EXISTS ((TABLE got EXCEPT ALL (%1$s)) UNION ALL ((%1$s) EXCEPT ALL TABLE got))', q) INTO same;
  DROP TABLE got;
  RETURN same;
END $$;

\set parts 8
\ir test/common/sql/col/f2/derived_flush_requests.sql
\set parts 48
\ir test/common/sql/col/f2/derived_flush_requests.sql

DROP SCHEMA derived_flush_requests;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
