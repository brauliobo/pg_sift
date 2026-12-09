\pset format unaligned
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET client_min_messages = notice;

CREATE TABLE orders (id int, score int, active bool);
INSERT INTO orders SELECT g, CASE WHEN g % 13 <> 0 THEN g % 101 END, g % 2 = 0 FROM generate_series(1, 15000) g;
DO $$
BEGIN
	EXECUTE 'CREATE INDEX orders_projection ON orders USING sift_proj (score)';
	RAISE EXCEPTION 'missing base was accepted';
EXCEPTION WHEN invalid_object_definition THEN
	NULL;
END
$$;

SET client_min_messages = warning;
CREATE INDEX orders_base ON orders USING sift_col (id, score, active) WITH (key_order = 'id');
DO $$
BEGIN
	EXECUTE 'CREATE INDEX orders_too_wide ON orders USING sift_proj (id, score, active, id, score, active, id, score, active)';
	RAISE EXCEPTION 'projection with too many sort keys was accepted';
EXCEPTION WHEN feature_not_supported THEN
	NULL;
END
$$;
SET client_min_messages = notice;
CREATE INDEX orders_projection ON orders USING sift_proj (score DESC NULLS LAST, id) WHERE active;
CREATE INDEX orders_explicit ON orders USING sift_proj (score DESC NULLS LAST) INCLUDE (id)
	WITH (base = 'orders_base', refresh = 'manual');
SELECT state, live_rows FROM sift.status('orders_projection');
SELECT count(*) FROM sift.check('orders_projection');
SELECT value AS base_rows_rescanned FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT sift.stats_reset();
SELECT busy, blocks_before > 0 AND blocks_after > 0 AS measured FROM sift.maintain('orders_explicit');
SELECT value AS unchanged_base_rows_rescanned FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT EXISTS (
	SELECT FROM pg_depend WHERE objid = 'orders_explicit'::regclass AND refobjid = 'orders_base'::regclass AND deptype = 'n'
) AS base_dependency;

SET sift.enable_agg = off;
CREATE TEMP TABLE wanted AS
	SELECT id, score FROM orders WHERE active ORDER BY score DESC NULLS LAST, id LIMIT 25;
SET sift.enable_agg = on;
SELECT count(*) FROM (
	(SELECT id, score FROM orders WHERE active ORDER BY score DESC NULLS LAST, id LIMIT 25)
	EXCEPT ALL TABLE wanted
) missing;

SET client_min_messages = warning;
CREATE INDEX orders_ranked ON orders USING sift_col (score, id, active) WITH (key_order = 'score DESC NULLS LAST, id');
SET client_min_messages = notice;
CREATE INDEX orders_auto ON orders USING sift_proj (score DESC NULLS LAST, id);
SET client_min_messages = warning;
REINDEX INDEX CONCURRENTLY orders_base;
SET client_min_messages = notice;
SELECT state FROM sift.status('orders_explicit');
SELECT busy FROM sift.maintain('orders_explicit');
SELECT state FROM sift.status('orders_explicit');

SELECT EXISTS (
	SELECT FROM pg_depend WHERE objid = 'orders_explicit'::regclass AND refobjid = 'orders_base'::regclass AND deptype = 'n'
) AS reindexed_dependency;
DO $$
BEGIN
	EXECUTE 'DROP INDEX orders_base';
	RAISE EXCEPTION 'pinned base was dropped';
EXCEPTION WHEN dependent_objects_still_exist THEN
	NULL;
END
$$;
DO $$
BEGIN
	EXECUTE $stmt$ALTER INDEX orders_explicit SET (base = 'missing')$stmt$;
	RAISE EXCEPTION 'missing base was accepted';
EXCEPTION WHEN invalid_object_definition THEN
	NULL;
END
$$;
ALTER INDEX orders_explicit SET (base = 'orders_ranked');
SELECT state FROM sift.status('orders_explicit');
SELECT busy FROM sift.maintain('orders_explicit');
SELECT state FROM sift.status('orders_explicit');
ALTER INDEX orders_explicit SET (base = 'auto');
DROP INDEX orders_base;
SELECT state FROM sift.status('orders_projection');
SELECT busy FROM sift.maintain('orders_projection');
SELECT state FROM sift.status('orders_projection');
SELECT EXISTS (
	SELECT FROM pg_depend WHERE objid = 'orders_projection'::regclass AND refobjid = 'orders_ranked'::regclass AND deptype = 'n'
) AS rebound_dependency;
DO $$
BEGIN
	EXECUTE 'DROP INDEX orders_ranked';
	RAISE EXCEPTION 'last covering base was dropped';
EXCEPTION WHEN dependent_objects_still_exist THEN
	NULL;
END
$$;
SELECT count(*) FROM sift.check('orders_projection');
SELECT segments > 0 FROM sift.worker_state('orders_projection');

CREATE TABLE events (id int, score int, active bool) USING sift_table;
INSERT INTO events SELECT id, score, active FROM orders;
CREATE INDEX CONCURRENTLY events_projection ON events USING sift_proj (score DESC NULLS LAST, id)
	WITH (populate = 'async', include = 'all') WHERE active;
SELECT state, live_rows FROM sift.status('events_projection');
SELECT count(*) FROM sift.check('events_projection');
VACUUM events;
SELECT busy FROM sift.maintain('events_projection');
SELECT state FROM sift.status('events_projection');
SELECT count(*) FROM (
	(SELECT id, score FROM events WHERE active ORDER BY score DESC NULLS LAST, id LIMIT 25)
	EXCEPT ALL TABLE wanted
) missing;

SET sift.dead_rewrite_pct = 100;
CREATE TABLE dense (id int, score int);
INSERT INTO dense SELECT g, 40001 - g FROM generate_series(1, 40000) g;
SET client_min_messages = warning;
CREATE INDEX dense_base ON dense USING sift_col (id, score) WITH (key_order = 'id');
SET client_min_messages = notice;
CREATE INDEX dense_projection ON dense USING sift_proj (score) WITH (refresh = 'manual');
CREATE TEMP TABLE original_gen AS SELECT part_gen FROM sift.parts('dense_base') WHERE level > 0;
DELETE FROM dense WHERE id <= 14000;
VACUUM (FREEZE, ANALYZE) dense;
SELECT p.part_gen = o.part_gen AND p.dead_rows = 14000 AS dense_dv
FROM sift.parts('dense_base') p CROSS JOIN original_gen o WHERE p.level > 0;
SELECT busy FROM sift.maintain('dense_projection');
SELECT state, live_rows FROM sift.status('dense_projection');
SET enable_sort = off;
EXPLAIN (COSTS OFF) SELECT score FROM dense ORDER BY score;
SELECT count(*), min(score), max(score) FROM (SELECT score FROM dense ORDER BY score) s;
RESET enable_sort;
SELECT count(*) FROM sift.check('dense_projection');

SET client_min_messages = warning;
CREATE TABLE divided (id int, score int) PARTITION BY RANGE (id);
CREATE TABLE divided_low PARTITION OF divided FOR VALUES FROM (0) TO (1000);
CREATE TABLE divided_high PARTITION OF divided FOR VALUES FROM (1000) TO (2000);
INSERT INTO divided SELECT g, g * 3 FROM generate_series(0, 1999) g;
CREATE INDEX divided_base ON divided USING sift_col (id, score);
CREATE INDEX divided_projection ON divided USING sift_proj (score);
CREATE INDEX divided_next ON divided USING sift_col (score, id) WITH (key_order = 'score');
DROP INDEX divided_base;
SELECT count(*) = 2 AS rebound_partitions
FROM pg_depend d
JOIN pg_inherits p ON p.inhrelid = d.objid AND p.inhparent = 'divided_projection'::regclass
JOIN pg_inherits b ON b.inhrelid = d.refobjid AND b.inhparent = 'divided_next'::regclass
WHERE d.classid = 'pg_class'::regclass AND d.refclassid = d.classid AND d.deptype = 'n';

DROP TABLE events, orders, wanted, dense, original_gen, divided;
DROP EXTENSION pg_sift;
