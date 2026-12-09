\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
\ir test/common/sql/col/f2/derived.sql
SET enable_partitionwise_aggregate = on;
SET enable_sort = off;

CREATE TABLE tenants (tenant_id int NOT NULL, member_id int NOT NULL, PRIMARY KEY (tenant_id, member_id));
INSERT INTO tenants SELECT i % 4, i FROM generate_series(1, 32) i;
CREATE TABLE orders (tenant_id int, id int, member_id int, vendor int, amount int, ordered_at date)
	PARTITION BY RANGE (tenant_id);
CREATE TABLE orders_first PARTITION OF orders FOR VALUES FROM (0) TO (2);
CREATE TABLE orders_second PARTITION OF orders FOR VALUES FROM (2) TO (4) PARTITION BY RANGE (tenant_id);
CREATE SCHEMA events;
CREATE TABLE events.orders_second_leaf PARTITION OF orders_second FOR VALUES FROM (2) TO (4);
INSERT INTO orders
SELECT i % 4, i, i % 32 + 1, i % 5, i % 29, DATE '2025-01-01' + i
FROM generate_series(1, 16000) i;
VACUUM (FREEZE, ANALYZE) orders_first, events.orders_second_leaf;

CREATE INDEX orders_base ON orders USING sift_col (member_id, ordered_at, tenant_id, id, vendor, amount)
	WITH (key_order = 'member_id, ordered_at', track_changes = 'ctid', preagg = 'off');
CREATE INDEX orders_other ON orders USING sift_col (id, member_id, ordered_at, tenant_id, vendor, amount)
	WITH (key_order = 'id', track_changes = 'ctid', preagg = 'off');
CREATE INDEX orders_sorted ON orders USING sift_proj (amount DESC, id) WITH (base = 'orders_base');
CREATE INDEX orders_summary ON orders USING sift_preagg (tenant_id, vendor) INCLUDE (amount)
	WITH (base = 'orders_base');
CREATE INDEX orders_scoped ON orders USING sift_scope (member_id, ordered_at)
	WITH (base = 'orders_base', pairs = 'tenants(member_id, tenant_id) using tenants_pkey',
		dims = 'vendor', measures = 'amount');

CREATE FUNCTION pg_temp.orders_bound(derived regclass, base regclass, leaves int)
RETURNS bool LANGUAGE sql AS $$
	SELECT count(*) = leaves AND bool_and(b.relid IS NOT NULL)
	FROM pg_partition_tree(derived) i
	JOIN pg_index y ON y.indexrelid = i.relid
	JOIN pg_depend d ON d.objid = i.relid AND d.classid = 'pg_class'::regclass
		AND d.refclassid = 'pg_class'::regclass AND d.objsubid = 0 AND d.refobjsubid = 0 AND d.deptype = 'n'
	JOIN pg_index x ON x.indexrelid = d.refobjid AND x.indrelid = y.indrelid
	JOIN pg_class c ON c.oid = x.indexrelid AND c.relam = (SELECT oid FROM pg_am WHERE amname = 'sift_col')
	LEFT JOIN pg_partition_tree(base) b ON b.relid = d.refobjid
	WHERE i.isleaf
$$;

SELECT 'initial bindings',
	pg_temp.orders_bound('orders_sorted', 'orders_base', 2),
	pg_temp.orders_bound('orders_summary', 'orders_base', 2),
	pg_temp.orders_bound('orders_scoped', 'orders_base', 2);
SELECT $$SELECT id, amount FROM orders ORDER BY amount DESC, id LIMIT 23 OFFSET 7$$ AS sort_q,
	$$SELECT tenant_id, vendor, count(*), sum(amount) FROM orders GROUP BY tenant_id, vendor$$ AS agg_q,
	$$SELECT vendor, count(*), sum(amount) FROM orders WHERE member_id IN (
		SELECT member_id FROM tenants WHERE tenant_id = 1) GROUP BY vendor$$ AS scope_q \gset
SELECT 'ordered projection', pg_temp.derived_same(:'sort_q', true),
	(SELECT count(*) FROM pg_temp.derived_nodes(pg_temp.derived_plan(:'sort_q', false, true)) n
	 WHERE n->>'Custom Plan Provider' = 'Sift Projection Scan') = 2;
SELECT 'partitionwise preaggregate', pg_temp.derived_same(:'agg_q'),
	(SELECT count(*) FROM pg_partition_tree('orders_summary') p JOIN pg_class c ON c.oid = p.relid WHERE p.isleaf
	 AND pg_temp.derived_uses(pg_temp.derived_plan(:'agg_q'), c.relname)) = 2;

ALTER INDEX orders_sorted SET (refresh = 'manual', populate = 'sync', base = 'orders_other');
DO $$
BEGIN
	ALTER INDEX orders_sorted SET (base = 'orders_missing');
	RAISE EXCEPTION 'ALTER INDEX accepted a missing parent base';
EXCEPTION WHEN invalid_object_definition THEN
	NULL;
END $$;
SELECT 'propagated base', pg_temp.orders_bound('orders_sorted', 'orders_other', 2);
ALTER INDEX orders_sorted RESET (populate, base);
ALTER INDEX orders_sorted SET (base = 'orders_base');

CREATE TABLE orders_third (ordered_at date, amount int, vendor int, member_id int, id int, tenant_id int);
INSERT INTO orders_third (tenant_id, id, member_id, vendor, amount, ordered_at)
SELECT 4, i, i % 32 + 1, i % 5, i % 29, DATE '2025-01-01' + i FROM generate_series(16001, 24000) i;
VACUUM (FREEZE, ANALYZE) orders_third;
ALTER TABLE orders ATTACH PARTITION orders_third FOR VALUES FROM (4) TO (5);
SELECT 'attached bindings',
	pg_temp.orders_bound('orders_sorted', 'orders_base', 3),
	pg_temp.orders_bound('orders_summary', 'orders_base', 3),
	pg_temp.orders_bound('orders_scoped', 'orders_base', 3);
SELECT 'refresh inherited', count(*) = 5 AND bool_and('refresh=manual' = ANY(c.reloptions))
FROM pg_partition_tree('orders_sorted') p JOIN pg_class c ON c.oid = p.relid;
SELECT 'attached parity', pg_temp.derived_same(:'sort_q', true), pg_temp.derived_same(:'agg_q'), pg_temp.derived_same(:'scope_q'),
	(SELECT count(*) FROM pg_temp.derived_nodes(pg_temp.derived_plan(:'sort_q', false, true)) n
	 WHERE n->>'Custom Plan Provider' = 'Sift Projection Scan') = 3;

SELECT inhrelid::regclass AS sorted_third FROM pg_inherits JOIN pg_index ON indexrelid = inhrelid
WHERE inhparent = 'orders_sorted'::regclass AND indrelid = 'orders_third'::regclass \gset
SELECT inhrelid::regclass AS base_third FROM pg_inherits JOIN pg_index ON indexrelid = inhrelid
WHERE inhparent = 'orders_base'::regclass AND indrelid = 'orders_third'::regclass \gset
ALTER TABLE orders DETACH PARTITION orders_third;
REINDEX INDEX :sorted_third;
ALTER INDEX orders_sorted RESET (refresh);
SELECT 'detached binding', pg_temp.orders_bound('orders_sorted', 'orders_base', 2),
	EXISTS (SELECT FROM pg_class WHERE oid = :'sorted_third'::regclass
		AND ARRAY['refresh=manual', 'base=' || (SELECT relname FROM pg_class WHERE oid = :'base_third'::regclass)] <@ reloptions);
SELECT 'detached parity', pg_temp.derived_same(:'sort_q', true), pg_temp.derived_same(:'agg_q');
ALTER TABLE orders ATTACH PARTITION orders_third FOR VALUES FROM (4) TO (5);
SELECT 'reattached binding', pg_temp.orders_bound('orders_sorted', 'orders_base', 3),
	NOT EXISTS (SELECT FROM pg_class WHERE oid = :'sorted_third'::regclass AND 'refresh=manual' = ANY(reloptions));

SELECT tree.relid AS sorted_second FROM pg_partition_tree('orders_sorted') tree
JOIN pg_index i ON i.indexrelid = tree.relid WHERE i.indrelid = 'orders_second'::regclass \gset
SELECT tree.relid AS base_second FROM pg_partition_tree('orders_base') tree
JOIN pg_index i ON i.indexrelid = tree.relid WHERE i.indrelid = 'orders_second'::regclass \gset
ALTER TABLE orders DETACH PARTITION orders_second;
SELECT 'detached subtree', pg_temp.orders_bound(:'sorted_second', :'base_second', 1),
	EXISTS (SELECT FROM pg_class WHERE oid = :'sorted_second'::regclass
		AND ('base=' || (SELECT relname FROM pg_class WHERE oid = :'base_second'::regclass)) = ANY(reloptions));
ALTER TABLE orders ATTACH PARTITION orders_second FOR VALUES FROM (2) TO (4);
SELECT 'reattached subtree', pg_temp.orders_bound('orders_sorted', 'orders_base', 3),
	pg_temp.derived_same(:'sort_q', true), pg_temp.derived_same(:'agg_q');
SELECT 'integrity', NOT EXISTS (SELECT FROM sift.check());

DROP TABLE orders, orders_third, tenants;
DROP SCHEMA events;
