\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift;
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SET enable_sort = off;

CREATE SCHEMA items;
CREATE TABLE items.orders (id int NOT NULL, tenant int, amount int);
INSERT INTO items.orders SELECT i, i % 5, i % 31 FROM generate_series(1, 16384) i;
CREATE INDEX orders_base ON items.orders USING sift_col (id, tenant, amount) WITH (preagg = 'off', track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) items.orders;
CREATE INDEX orders_summary ON items.orders USING sift_preagg (tenant) INCLUDE (amount)
	WITH (granularity = 'part', base = 'items.orders_base');
SELECT 'SELECT tenant, sum(amount), count(*) FROM items.orders WHERE tenant >= 3 GROUP BY tenant' AS orders_q \gset
SELECT 'filtered part', pg_temp.derived_same(:'orders_q'),
	pg_temp.derived_uses(pg_temp.derived_plan(:'orders_q'), 'orders_summary');
DROP INDEX items.orders_summary;
CREATE INDEX orders_summary ON items.orders USING sift_preagg (tenant) INCLUDE (amount)
	WITH (granularity = 'global');
SELECT 'filtered global', pg_temp.derived_same(:'orders_q'),
	jsonb_path_exists(pg_temp.derived_plan(:'orders_q'), '$.**."Global Rollups Used" ? (@ > 0)');
SELECT 'summary check', pg_temp.derived_clean('items.orders_summary');
DROP INDEX items.orders_summary;

SET sift.agg_force = off;
CREATE INDEX orders_by_id ON items.orders USING sift_proj (id) INCLUDE (amount) WITH (base = 'items.orders_base');
ALTER INDEX items.orders_base RENAME TO orders_next;
SELECT 'renamed base', reloptions @> ARRAY['base=items.orders_next']
	FROM pg_class WHERE oid = 'items.orders_by_id'::regclass;
SELECT 'reverse without nulls', pg_temp.derived_same(q, true), pg_temp.derived_uses(pg_temp.derived_plan(q), 'orders_by_id')
	FROM (VALUES ('SELECT id, amount FROM items.orders ORDER BY id DESC NULLS LAST LIMIT 16')) v(q);
DROP INDEX items.orders_by_id;

CREATE INDEX orders_by_id ON items.orders USING sift_proj (id) INCLUDE (amount);
CREATE INDEX orders_base ON items.orders USING sift_col (id, amount) WITH (preagg = 'off');
CREATE INDEX orders_pinned ON items.orders USING sift_proj (id) WITH (base = 'orders_next');
\set VERBOSITY terse
\set ON_ERROR_STOP off
DROP INDEX CONCURRENTLY items.orders_next;
\set ON_ERROR_STOP on
SELECT 'failed concurrent drop restores binding', EXISTS (
	SELECT FROM pg_depend WHERE classid = 'pg_class'::regclass AND refclassid = 'pg_class'::regclass
		AND objid = 'items.orders_by_id'::regclass AND refobjid = 'items.orders_next'::regclass AND deptype = 'n'
);
DROP INDEX items.orders_pinned;
DROP INDEX items.orders_next CASCADE;
SELECT 'auto rebind after cascade', to_regclass('items.orders_by_id') IS NOT NULL;
SELECT NOT busy AS maintained FROM sift.maintain('items.orders_by_id');
SELECT 'projection check', pg_temp.derived_clean('items.orders_by_id');

CREATE TABLE items.events (k bytea, id int, label text, member uuid, amount numeric(12,3), x real, y double precision)
	USING sift_table;
INSERT INTO items.events
SELECT CASE WHEN i % 11 <> 0 THEN decode(lpad(to_hex(i), 8, '0'), 'hex') END, i, 'item ' || i,
	md5(i::text)::uuid, i * 0.125, i / 3.0, i / 7.0 FROM generate_series(1, 16384) i;
VACUUM (FREEZE, ANALYZE) items.events;
CREATE INDEX events_by_k ON items.events USING sift_proj (k, id) INCLUDE (label, member, amount, x, y);
SELECT 'SELECT k, id, label, member, amount, x, y FROM items.events WHERE k >= decode(''00001000'', ''hex'') ORDER BY k DESC, id DESC LIMIT 16' AS events_q \gset
SELECT 'table projection', pg_temp.derived_same(:'events_q', true),
	EXISTS (SELECT FROM pg_temp.derived_nodes(pg_temp.derived_plan(:'events_q')) n
		WHERE n->>'Projection' = 'events_by_k' AND n->>'Index Only' = 'true' AND n->>'Heap Fetches' = '0');
SELECT 'table projection check', pg_temp.derived_clean('items.events_by_k');

DROP TABLE items.orders, items.events;
DROP SCHEMA items;
DROP EXTENSION pg_sift;
