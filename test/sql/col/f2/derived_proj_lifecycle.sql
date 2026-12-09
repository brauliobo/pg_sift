\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SET enable_sort = off;
CREATE SCHEMA derived_proj_lifecycle;
SET search_path = derived_proj_lifecycle, public;

CREATE TABLE orders (id int, priority int, amount int, archived_at date, memo text)
	WITH (autovacuum_enabled = off);
INSERT INTO orders
SELECT i, CASE WHEN i % 11 <> 0 THEN i % 19 END, i * 2,
	CASE WHEN i % 7 = 0 THEN DATE '2025-01-01' END, 'order ' || i
FROM generate_series(1, 8400) i;
VACUUM (FREEZE, ANALYZE) orders;

DO $$
DECLARE hint text;
BEGIN
	BEGIN
		CREATE INDEX orders_missing ON orders USING sift_proj (priority DESC NULLS LAST, id);
	EXCEPTION WHEN OTHERS THEN
		GET STACKED DIAGNOSTICS hint = PG_EXCEPTION_HINT;
		IF SQLERRM ~ 'base|cover' AND hint <> '' THEN
			RETURN;
		END IF;
		RAISE;
	END;
	RAISE EXCEPTION 'sift_proj accepted a table with no covering base';
END $$;
\echo rejected missing base

CREATE INDEX orders_wide ON orders USING sift_col (priority, id, amount, archived_at, memo)
	WITH (key_order = 'id', preagg = 'off');
SET client_min_messages = notice;
\set VERBOSITY terse
CREATE INDEX orders_auto ON orders USING sift_proj (priority DESC NULLS LAST, id)
	INCLUDE (amount) WITH (refresh = 'vacuum') WHERE archived_at IS NULL;
SET client_min_messages = warning;
SELECT $$SELECT id, priority, amount FROM orders WHERE archived_at IS NULL
	ORDER BY priority DESC NULLS LAST, id$$ AS q \gset
SELECT 'explicit include', pg_temp.derived_same(:'q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'q', false, true), 'orders_auto');

CREATE INDEX orders_narrow ON orders USING sift_col (priority, id, amount, archived_at)
	WITH (key_order = 'priority DESC NULLS LAST, id', preagg = 'off');
SET client_min_messages = notice;
CREATE INDEX orders_ranked ON orders USING sift_proj (priority DESC NULLS LAST, id)
	INCLUDE (amount) WHERE archived_at IS NULL;
SET client_min_messages = warning;
CREATE INDEX orders_pinned ON orders USING sift_proj (priority DESC NULLS LAST, id)
	WITH (base = 'orders_wide', refresh = 'vacuum');
SELECT $$SELECT id, priority, memo FROM orders ORDER BY priority DESC NULLS LAST, id$$ AS all_q \gset
SELECT 'all base columns', pg_temp.derived_same(:'all_q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'all_q', false, true), 'orders_pinned');
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT 'projection scans counted', idx_scan >= 1 FROM pg_stat_user_indexes WHERE indexrelid = 'orders_pinned'::regclass;

REINDEX INDEX CONCURRENTLY orders_wide;
SELECT 'explicit reindex before refresh', pg_temp.derived_same(:'all_q', true);
VACUUM (FREEZE, ANALYZE) orders;
SELECT 'explicit name survives reindex', pg_temp.derived_same(:'all_q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'all_q', false, true), 'orders_pinned');
DROP INDEX orders_ranked, orders_pinned, orders_narrow;
CREATE INDEX orders_next ON orders USING sift_col (priority, id, amount, archived_at)
	WITH (key_order = 'priority DESC NULLS LAST, id', preagg = 'off');
CREATE INDEX orders_partial_cols ON orders USING sift_col (id, priority)
	WITH (key_order = 'id', preagg = 'off');
DO $$
DECLARE base_name text;
BEGIN
	FOREACH base_name IN ARRAY ARRAY['missing_base', 'orders_partial_cols'] LOOP
		BEGIN
			EXECUTE format('ALTER INDEX orders_auto SET (base = %L)', base_name);
		EXCEPTION WHEN OTHERS THEN
			IF SQLERRM ~ 'base|cover' THEN
				CONTINUE;
			END IF;
			RAISE;
		END;
		RAISE EXCEPTION 'ALTER INDEX accepted invalid base "%"', base_name;
	END LOOP;
END $$;
\echo rejected missing and non-covering bases

ALTER INDEX orders_auto SET (base = 'orders_wide');
SELECT 'pinned dependency', EXISTS (
	SELECT FROM pg_depend
	WHERE classid = 'pg_class'::regclass AND objid = 'orders_auto'::regclass AND objsubid = 0
		AND refclassid = 'pg_class'::regclass AND refobjid = 'orders_wide'::regclass AND refobjsubid = 0
		AND deptype = 'n'
);
DO $$
BEGIN
	DROP INDEX orders_wide;
	RAISE EXCEPTION 'DROP INDEX accepted a pinned base with a covering replacement';
EXCEPTION WHEN dependent_objects_still_exist THEN
	NULL;
END $$;
\echo retained pinned base

ALTER INDEX orders_auto SET (base = 'auto');
DROP INDEX orders_wide;
SELECT 'blue-green dependency', EXISTS (
	SELECT FROM pg_depend
	WHERE classid = 'pg_class'::regclass AND objid = 'orders_auto'::regclass AND objsubid = 0
		AND refclassid = 'pg_class'::regclass AND refobjid = 'orders_next'::regclass AND refobjsubid = 0
		AND deptype = 'n'
);
INSERT INTO orders VALUES (8401, NULL, 240, NULL, 'new order');
UPDATE orders SET priority = NULL, amount = -42 WHERE id = 1;
DELETE FROM orders WHERE id = 2;
SELECT 'blue-green before refresh', pg_temp.derived_same(:'q', true);
VACUUM (FREEZE, ANALYZE) orders;
SELECT 'blue-green rebind', pg_temp.derived_same(:'q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'q', false, true), 'orders_auto');
REINDEX INDEX CONCURRENTLY orders_next;
SELECT 'auto reindex before refresh', pg_temp.derived_same(:'q', true);
VACUUM (FREEZE, ANALYZE) orders;
SELECT 'auto rebind after reindex', pg_temp.derived_same(:'q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'q', false, true), 'orders_auto');
DO $$
BEGIN
	DROP INDEX orders_next;
	RAISE EXCEPTION 'DROP INDEX accepted a base with a dependent projection';
EXCEPTION WHEN dependent_objects_still_exist THEN
	NULL;
END $$;
SELECT 'last base retained', pg_temp.derived_same(:'q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'q', false, true), 'orders_auto'),
	pg_temp.derived_clean('orders_next', 'orders_auto');
DROP INDEX orders_next CASCADE;
SELECT 'cascade removed both indexes', to_regclass('orders_next') IS NULL AND to_regclass('orders_auto') IS NULL;

CREATE TABLE events (LIKE orders) USING sift_table WITH (autovacuum_enabled = off);
INSERT INTO events SELECT * FROM orders;
VACUUM (FREEZE, ANALYZE) events;
CREATE INDEX events_proj ON events USING sift_proj (priority DESC NULLS LAST, id)
	INCLUDE (amount) WHERE archived_at IS NULL;
SELECT replace(:'q', 'FROM orders', 'FROM events') AS events_q \gset
SELECT 'sift_table projection', pg_temp.derived_same(:'events_q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'events_q', false, true), 'events_proj'),
	pg_temp.derived_clean('events', 'events_proj');
CREATE INDEX events_all ON events USING sift_proj (priority DESC NULLS LAST, id);
SELECT replace(:'all_q', 'FROM orders', 'FROM events') AS events_all_q \gset
SELECT 'sift_table all columns', pg_temp.derived_same(:'events_all_q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'events_all_q', false, true), 'events_all'),
	pg_temp.derived_clean('events_all');
DROP TABLE orders, events;
DROP SCHEMA derived_proj_lifecycle;
