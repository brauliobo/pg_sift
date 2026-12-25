\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
\ir test/common/sql/col/f2/derived.sql
CREATE EXTENSION pg_sift_test;
CREATE SCHEMA derived_scale_bounds;
SET search_path = derived_scale_bounds, public;

CREATE FUNCTION pg_temp.packed_granules(query text) RETURNS int LANGUAGE sql AS $$
	SELECT max((value #>> '{}')::int)
	FROM (SELECT pg_temp.derived_plan(query) AS plan OFFSET 0) p
	CROSS JOIN (VALUES ('Answered From Stored Aggregates'), ('Pre-Aggregated Granules')) AS metric(key)
	CROSS JOIN LATERAL jsonb_path_query(p.plan, format('$.**."%s"', metric.key)::jsonpath) value
$$;

SET sift.test_limits = 'f2_granule_rows=256,l0_slab_flush_rows=1024';
SET sift.agg_force = on;
CREATE TABLE facts (id int PRIMARY KEY, entity_id int, event_date date, deleted_at date, items jsonb, metrics jsonb)
WITH (autovacuum_enabled = off);
ALTER TABLE facts ALTER COLUMN items SET STORAGE EXTERNAL, ALTER COLUMN metrics SET STORAGE EXTERNAL;
CREATE INDEX facts_col ON facts USING sift_col (event_date, id, entity_id, deleted_at, items, metrics)
WITH (key_order = 'event_date, id', time_slice = '1 day', preagg = 'off', track_changes = 'id',
	paths = 'items[]{score float8}, metrics.* float8');
CREATE TEMP TABLE docs AS
SELECT seed, (SELECT jsonb_agg(jsonb_build_object('score', (j + seed) % 16, 'text', repeat(md5((seed * 32 + j)::text), 3)))
	FROM generate_series(1, 32) j) AS items,
	(SELECT jsonb_object_agg(md5(k::text), (k + seed) % 19) FROM generate_series(1, 64) k) AS metrics
FROM generate_series(0, 15) seed;
SELECT format($load$INSERT INTO facts
	SELECT i, i %% 61, DATE '2025-01-01' + (i - 1) / 1024, CASE WHEN i %% 17 = 0 THEN DATE '2025-02-01' END, items, metrics
	FROM generate_series(%s, %s) i JOIN docs ON seed = i %% 16$load$, day * 1024 + 1, (day + 1) * 1024)
FROM generate_series(0, 15) day ORDER BY day \gexec
SELECT sift._test_f2_slab_flush('facts_col', part_id, key_lo)
FROM sift._test_f2_partitions('facts_col') \g /dev/null
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP OFF) facts;
CREATE INDEX facts_pa ON facts USING sift_preagg (event_date)
WITH (granularity = 'granule', unnest = 'items.*',
	measures = 'avg(score), count(distinct id), count(distinct entity_id), buckets(score, 6.0, 8.0), per_fact')
WHERE deleted_at IS NULL;
SELECT count(*) AS facts_parts, sum(granules) AS facts_granules FROM sift.parts('facts_col') WHERE kind = 'immutable' \gset
SELECT 'facts fixture', :facts_parts >= 16, pg_relation_size(reltoastrelid) > 0
FROM pg_class WHERE oid = 'facts'::regclass;
SELECT 'facts footprint', count(*) <= :facts_parts,
	pg_relation_size('facts_pa') * 2 < pg_relation_size('facts_col')
FROM sift.parts('facts_pa');

SELECT $$SELECT event_date, avg(score), count(DISTINCT id), count(DISTINCT entity_id),
	count(*) FILTER (WHERE score < 6), count(*) FILTER (WHERE score >= 6 AND score < 8),
	count(*) FILTER (WHERE score >= 8)
FROM (
	SELECT id, event_date, entity_id, avg(i.score) AS score
	FROM facts CROSS JOIN LATERAL jsonb_to_recordset(items) AS i(score float8)
	WHERE deleted_at IS NULL GROUP BY id, event_date, entity_id
) facts GROUP BY event_date$$ AS facts_q \gset
SELECT 'facts initial', pg_temp.derived_same(:'facts_q'),
	pg_temp.packed_granules(:'facts_q') = :facts_granules;
DELETE FROM facts WHERE id IN (1, 1025, 2049);
UPDATE facts SET items = '[{"score":3},{"score":11}]' WHERE id IN (2, 1026, 2050);
VACUUM (INDEX_CLEANUP ON) facts;
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT 'facts refreshed', pg_temp.derived_same(:'facts_q'),
	pg_temp.packed_granules(:'facts_q') > 0, pg_temp.derived_clean('facts_col', 'facts_pa');
DROP TABLE facts;
RESET sift.test_limits;
RESET sift.agg_force;

CREATE TABLE org_members (member_id int, tenant_id int, PRIMARY KEY (tenant_id, member_id));
INSERT INTO org_members SELECT i, i % 16 FROM generate_series(0, 499) i;
CREATE INDEX org_members_col ON org_members USING sift_col (member_id, tenant_id) WITH (track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) org_members;

CREATE TABLE events (
	id int, entity_id int, event_date date, amount int, flag int,
	c01 int, c02 int, c03 int, c04 int, c05 int, c06 int, c07 int, c08 int,
	c09 int, c10 int, c11 int, c12 int, c13 int, c14 int, c15 int,
	metrics jsonb, items jsonb, memo int
) WITH (autovacuum_enabled = off);
SELECT $load$INSERT INTO events
SELECT i, i %% 500, DATE '2025-01-01' + i / 500, i %% 97, i %% 2,
	h %% 16, (h + i) %% 16, i %% 4, h + i %% 5, h + i %% 7, h + i %% 11, h + i %% 13, h + i %% 17,
	h + i %% 19, h + i %% 23, h + i %% 29, h + i %% 31, h + i %% 37, h + i %% 41, h + i %% 43,
	(ARRAY['{"first":3,"second":8}', '{"first":6,"second":9}', '{"second":5}']::jsonb[])[1 + i %% 3],
	(ARRAY['[{"kind":1,"score":4}]', '[{"kind":2,"score":9}]', '[]']::jsonb[])[1 + i %% 3], 0
FROM generate_series(%s, %s) i CROSS JOIN LATERAL (SELECT hashint4(i) & 65535 AS h) sample$load$ AS load \gset
-- 200000 rows exercise the footprint and buffer ratios across at least 16 immutable parts.
SELECT format(:'load', 1, 198000) \gexec
ALTER TABLE events SET (fillfactor = 45);
SELECT format(:'load', 198001, 200000) \gexec
VACUUM (FREEZE, ANALYZE) events;
BEGIN;
SET LOCAL maintenance_work_mem = '4MB';
SET LOCAL temp_file_limit = 0;
CREATE INDEX events_col ON events USING sift_col (
	id, entity_id, event_date, amount, flag, c01, c02, c03, c04, c05, c06, c07, c08,
	c09, c10, c11, c12, c13, c14, c15, metrics, items
) WITH (key_order = 'entity_id, event_date', preagg = 'basic', paths = 'metrics.* int4, items[]{kind int4, score int4}');
COMMIT;
SELECT 'base fixture', count(*) >= 16, sum(rows) = 200000,
	sum(preagg_bytes) = 0
FROM sift.parts('events_col') WHERE kind = 'immutable';

SELECT $$SELECT c03, count(*), sum(amount), sum(c04), sum(c05), sum(c06), sum(c07), sum(c08)
	FROM events GROUP BY c03$$ AS rollup_q \gset
CREATE TEMP TABLE global_plans (mode text PRIMARY KEY, plan jsonb, user_blocks bigint);
CREATE TEMP VIEW rollup_io AS
SELECT heap_blks_read + heap_blks_hit + idx_blks_read + idx_blks_hit AS blocks
FROM pg_statio_user_tables WHERE relid = 'events'::regclass;
SET sift.enable_agg = on;
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT blocks AS before_rollup FROM rollup_io \gset
SELECT pg_temp.derived_plan(:'rollup_q') AS rollup_plan \gset
SELECT pg_stat_force_next_flush() \g /dev/null
INSERT INTO global_plans SELECT 'base', :'rollup_plan'::jsonb, blocks - :before_rollup FROM rollup_io;

CREATE TEMP VIEW event_io AS
SELECT t.seq_scan, i.heap_blks_read + i.heap_blks_hit AS heap_blks, t.n_tup_hot_upd
FROM pg_stat_user_tables t JOIN pg_statio_user_tables i USING (relid)
WHERE relid = 'events'::regclass;
CREATE TEMP TABLE io_before AS SELECT * FROM event_io WITH NO DATA;

SELECT 'TRUNCATE io_before',
	'DO $$ BEGIN PERFORM pg_stat_force_next_flush(), pg_stat_clear_snapshot(); END $$',
	'INSERT INTO io_before SELECT * FROM event_io',
	format('CREATE INDEX %I ON events USING %s WITH (populate = %L, refresh = ''manual''%s)', name, spec, populate, opts),
	'DO $$ BEGIN PERFORM pg_stat_force_next_flush(), pg_stat_clear_snapshot(); END $$',
	format('SELECT %L, a.seq_scan - b.seq_scan = 0, a.heap_blks - b.heap_blks = 0 FROM event_io a CROSS JOIN io_before b', name)
FROM (VALUES
	(1, 'events_proj', 'sift_proj (amount DESC NULLS LAST, id) INCLUDE (entity_id)', 'sync', ''),
	(2, 'events_proj_async', 'sift_proj (amount DESC NULLS LAST, id)', 'async', ''),
	(3, 'events_part', 'sift_preagg (c01) INCLUDE (amount)', 'sync', ', granularity = ''part'''),
	(4, 'events_pa_async', 'sift_preagg (flag) INCLUDE (amount)', 'async', ''),
	(5, 'events_scope', 'sift_scope (entity_id, event_date)', 'sync', ', pairs = ''org_members(member_id, tenant_id)'', dims = ''flag'', measures = ''amount'''),
	(6, 'events_scope_async', 'sift_scope (entity_id, event_date)', 'async', ', pairs = ''org_members(member_id, tenant_id)'', dims = ''flag'', measures = ''amount'''),
	(7, 'events_granule', 'sift_preagg (c02) INCLUDE (amount)', 'sync', ', granularity = ''granule'''),
	(8, 'events_global', 'sift_preagg (c03)', 'sync',
		', granularity = ''global'', measures = ''count(*), sum(amount), sum(c04), sum(c05), sum(c06), sum(c07), sum(c08)''')
) builds(ord, name, spec, populate, opts) ORDER BY ord \gexec

SELECT 'size bounds', pg_relation_size('events_part') * 100 <= pg_relation_size('events_col') * 15,
	pg_relation_size('events_granule') * 100 <= pg_relation_size('events_col') * 25,
	pg_relation_size('events_global') * 20 <= pg_relation_size('events_col') + 20 * 131072,
	pg_temp.derived_clean('events_part', 'events_granule', 'events_pa_async');
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT blocks AS before_rollup FROM rollup_io \gset
SELECT pg_temp.derived_plan(:'rollup_q') AS rollup_plan \gset
SELECT pg_stat_force_next_flush() \g /dev/null
INSERT INTO global_plans SELECT 'derived', :'rollup_plan'::jsonb, blocks - :before_rollup FROM rollup_io;
DROP VIEW rollup_io;
SELECT 'global rollup', pg_temp.derived_same(:'rollup_q'),
	(derived.plan->>'Actual Rows')::numeric::int = 4,
	derived.user_blocks BETWEEN 1 AND 64 AND coalesce((derived.plan->>'Temp Read Blocks')::int, 0) = 0 AND coalesce((derived.plan->>'Temp Written Blocks')::int, 0) = 0,
	pg_temp.derived_uses(base.plan, 'events_col'), base.user_blocks >= 8 * derived.user_blocks
FROM global_plans derived CROSS JOIN global_plans base WHERE derived.mode = 'derived' AND base.mode = 'base';
SELECT 'global plan', pg_temp.derived_uses(plan, 'events_global'),
	(jsonb_path_query_first(plan, '$.**."Global Rollups Used"') #>> '{}')::int = 1,
	(jsonb_path_query_first(plan, '$.**."Unmerged Delta Parts"') #>> '{}')::int BETWEEN 0 AND 2
FROM global_plans WHERE mode = 'derived';

TRUNCATE io_before;
SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot() \g /dev/null
INSERT INTO io_before SELECT * FROM event_io;
UPDATE events SET memo = 1 WHERE id > 198000;
SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot() \g /dev/null
SELECT 'HOT updates', a.n_tup_hot_upd - b.n_tup_hot_upd >= 1950 FROM event_io a CROSS JOIN io_before b;
CREATE TEMP TABLE sizes_before AS
SELECT indexrelid, pg_relation_size(indexrelid) AS bytes
FROM pg_index JOIN pg_class ON pg_class.oid = indexrelid JOIN pg_am ON pg_am.oid = pg_class.relam
WHERE indrelid = 'events'::regclass AND amname IN ('sift_proj', 'sift_preagg', 'sift_scope');
UPDATE events SET amount = amount + 100 WHERE id > 198000;
SELECT 'no derived writes', count(*) = 8 AND bool_and(pg_relation_size(indexrelid) = bytes) FROM sizes_before;
SELECT 'global with unmerged changes', pg_temp.derived_same(:'rollup_q'),
	pg_temp.derived_clean('events_col', 'events_proj', 'events_proj_async', 'events_part',
		'events_pa_async', 'events_granule', 'events_global', 'events_scope', 'events_scope_async');

CREATE TABLE items (id int, kind int, amount int) WITH (autovacuum_enabled = off);
CREATE INDEX items_col ON items USING sift_col (id, kind, amount) WITH (key_order = 'id', preagg = 'off');
SELECT format('INSERT INTO items SELECT i, i %% 13, i %% 17 FROM generate_series(%s, %s) i', 12500 * b + 1, 12500 * (b + 1))
FROM generate_series(0, 3) b ORDER BY b \gexec
ANALYZE items;
CREATE INDEX items_pa ON items USING sift_preagg (kind) INCLUDE (amount) WITH (refresh = 'manual');
SELECT 'four linked inputs', count(*) = 4 AND bool_and(level = 1), sum(rows) = 50000
FROM sift.parts('items_col') WHERE kind = 'immutable';
SELECT value AS rows_before FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned' \gset
SELECT sift.merge('items_col', true) \g /dev/null
SELECT sift.maintain('items_pa') \g /dev/null
SELECT 'one compacted output', count(*) = 1 AND bool_and(level = 2), sum(rows) = 50000
FROM sift.parts('items_col') WHERE kind = 'immutable';
SELECT 'algebraic merge', value - :rows_before = 0
FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT $$SELECT kind, count(*), sum(amount) FROM items GROUP BY kind$$ AS items_q \gset
SELECT 'compacted answer', pg_temp.derived_same(:'items_q'),
	pg_temp.derived_uses(q.plan, 'items_pa'),
	(jsonb_path_query_first(q.plan, '$.**."Answered From Stored Aggregates"') #>> '{}')::int > 0,
	pg_temp.derived_clean('items_col', 'items_pa')
FROM (SELECT pg_temp.derived_plan(:'items_q') AS plan OFFSET 0) q;
DROP INDEX items_pa;
BEGIN;
SET LOCAL maintenance_work_mem = '1MB';
SET LOCAL temp_file_limit = 0;
CREATE INDEX items_granules ON items USING sift_preagg (id) INCLUDE (amount)
	WITH (granularity = 'granule', refresh = 'manual');
COMMIT;
SELECT 'batched index coverage', count(*) > 1, sum(rows) = 50000,
	sum(granules) = (SELECT sum(granules) FROM sift.parts('items_col') WHERE kind = 'immutable'),
	pg_temp.derived_clean('items_granules')
FROM sift.parts('items_granules');

BEGIN;
SET LOCAL sift.agg_force = on;
SELECT $$SELECT count(*), sum(amount) FROM items$$ AS items_granules_q \gset
SELECT 'batched aggregate answer', pg_temp.derived_same(:'items_granules_q'),
	pg_temp.derived_uses(plan, 'items_granules'),
	(jsonb_path_query_first(plan, '$.**."Answered From Stored Aggregates"') #>> '{}')::int =
		(SELECT sum(granules) FROM sift.parts('items_col') WHERE kind = 'immutable')
FROM (SELECT pg_temp.derived_plan(:'items_granules_q') AS plan OFFSET 0) q;
COMMIT;

CREATE TABLE samples (id int, kind int, amount int, actor uuid) WITH (autovacuum_enabled = off);
CREATE INDEX samples_col ON samples USING sift_col (id, kind, amount, actor)
	WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
SELECT $load$INSERT INTO samples SELECT i, i %% 5, i %% 19 + %s, md5((i %% 23 + %s)::text)::uuid
FROM generate_series(%s, %s) i$load$ AS sample_load \gset
SELECT format(:'sample_load', 0, b, 12500 * b + 1, 12500 * (b + 1)) FROM generate_series(0, 7) b ORDER BY b \gexec
CREATE INDEX samples_global ON samples USING sift_preagg (kind)
	WITH (granularity = 'global', refresh = 'manual', measures = 'sum(amount), count(DISTINCT actor)', sketches = 'hll(actor), kll(amount)');
SELECT 'initial global size', count(*) >= 8 FROM sift.parts('samples_col') WHERE kind = 'immutable';
SELECT $$SELECT kind, count(*), sum(amount), count(DISTINCT actor), sift.approx_count_distinct(actor)
	FROM samples GROUP BY kind$$ AS samples_q \gset

SELECT 'DO $$ BEGIN PERFORM sift.stats_reset(); END $$',
	format(:'sample_load', b, b, 12500 * b + 1, 12500 * (b + 1)),
	'DO $$ BEGIN PERFORM sift.maintain(''samples_global''); END $$',
	format('SELECT %L, value = 2 FROM sift.stats(local => true) WHERE name = %L', 'append fold', 'global_rollup_inputs')
FROM generate_series(8, 10) b ORDER BY b \gexec
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP OFF) samples;
SELECT sealed FROM sift.parts('samples_col') p
CROSS JOIN LATERAL sift._test_f2_seal('samples_col', p.part_id, NULL, p.part_gen) WHERE kind = 'immutable' \g /dev/null
SELECT sift._test_f2_track_seal_step('samples_col', true, NULL) \g /dev/null
SELECT 'incremental global answer', pg_temp.derived_same(:'samples_q'),
	(jsonb_path_query_first(pg_temp.derived_plan(:'samples_q'), '$.**."Global Rollups Used"') #>> '{}')::int = 1,
	sift.approx_percentile('samples_global', 'amount', 0) = min(amount),
	sift.approx_percentile('samples_global', 'amount', 1) = max(amount)
FROM samples;
DELETE FROM samples WHERE id <= 1000;
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('samples_global') \g /dev/null
SELECT 'dirty member full fold', value > 2, pg_temp.derived_same(:'samples_q')
FROM sift.stats(local => true) WHERE name = 'global_rollup_inputs';
SELECT sift.merge('samples_col', true) \g /dev/null
SELECT sift.maintain('samples_global') \g /dev/null
SELECT 'compacted global answer', pg_temp.derived_same(:'samples_q'), pg_temp.derived_clean('samples_global');

SET sift.test_limits = 'f2_granule_rows=256,l0_slab_flush_rows=1024';
SET sift.agg_force = on;
CREATE TABLE vendors (id int PRIMARY KEY, category text NOT NULL);
CREATE TABLE category_map (id int PRIMARY KEY, category text, kind text, subkind text, mapped_kind text NOT NULL,
	mapped_subkind text NOT NULL, UNIQUE (category, kind, subkind));
INSERT INTO vendors VALUES (1, 'a'), (2, 'b');
INSERT INTO category_map VALUES (1, 'a', 'first', 'one', 'a', 'x'), (2, 'b', 'first', 'one', 'b', 'x');
CREATE INDEX vendors_col ON vendors USING sift_col (id, category) WITH (track_changes = 'id');
CREATE INDEX category_map_col ON category_map USING sift_col (id, category, kind, subkind, mapped_kind, mapped_subkind) WITH (track_changes = 'id');
VACUUM (FREEZE, ANALYZE) vendors, category_map;

CREATE TABLE orders (id int PRIMARY KEY, occurred date, vendor_id int, metrics jsonb, events jsonb)
WITH (autovacuum_enabled = off);
CREATE INDEX orders_col ON orders USING sift_col (occurred, id, vendor_id, metrics, events)
WITH (key_order = 'occurred, id', time_slice = '1 day', preagg = 'off', track_changes = 'id',
	paths = 'metrics.* float8, events.mapped astext, events.items[]{kind astext, subkind astext, score float8}');
SELECT format($load$INSERT INTO orders
	SELECT i, DATE '2025-01-01' + (i - 1) / 1024, 1 + i %% 2, jsonb_build_object('first', i %% 11, 'second', i %% 13),
		jsonb_build_object('items', jsonb_build_array(jsonb_build_object('kind', 'first', 'subkind', 'one', 'score', i %% 11)))
			|| CASE WHEN (i - 1) %% 1024 < 256 THEN '{"mapped":"yes"}'::jsonb ELSE '{}'::jsonb END
	FROM generate_series(%s, %s) i$load$, b * 1024 + 1, (b + 1) * 1024)
FROM generate_series(0, 15) b ORDER BY b \gexec
SELECT sift._test_f2_slab_flush('orders_col', part_id, key_lo)
FROM sift._test_f2_partitions('orders_col') \g /dev/null
VACUUM (FREEZE, ANALYZE) orders;
CREATE INDEX orders_map ON orders USING sift_preagg (vendor_id)
WITH (unnest = 'metrics.*', granularity = 'granule', refresh = 'manual',
	measures = 'avg(value), count(DISTINCT id), buckets(value, 6, 8), per_fact');
CREATE INDEX orders_items ON orders USING sift_preagg (vendor_id)
WITH (unnest = 'events.items', granularity = 'granule', refresh = 'manual', dims = 'mapped_kind, mapped_subkind',
	measures = 'avg(score), buckets(score, 6, 8), per_fact',
	list_lookup = 'vendor_id -> vendors(id, category) | category_map(category, kind=kind, subkind=subkind) -> (mapped_kind, mapped_subkind) bypass events.mapped');

SELECT count(*) AS base_parts, sum(granules) AS base_granules
FROM sift.parts('orders_col') WHERE kind = 'immutable' \gset
SELECT 'packed fixture', :base_parts >= 16, :base_granules >= 64;
SELECT idx, (SELECT count(*) FROM sift.parts(idx::regclass)) <= :base_parts,
	pg_relation_size(idx::regclass) * 2 <= pg_relation_size('orders_col') * 3 + 262144
FROM (VALUES ('orders_map'), ('orders_items')) AS indexes(idx);

SELECT $$SELECT o.vendor_id, m.key, count(DISTINCT o.id), round(avg(m.value::float8)::numeric, 8),
	count(*) FILTER (WHERE m.value::float8 < 6), count(*) FILTER (WHERE m.value::float8 >= 8)
FROM orders o CROSS JOIN LATERAL jsonb_each_text(o.metrics) m GROUP BY 1, 2$$ AS packed_map_q,
$$WITH mapped AS NOT MATERIALIZED (
	SELECT o.id, o.vendor_id, m.kind AS mapped_kind, m.subkind AS mapped_subkind, m.score
	FROM orders o JOIN vendors v ON v.id = o.vendor_id
	JOIN LATERAL (
		SELECT CASE WHEN jsonb_exists(o.events, 'mapped') THEN i.kind ELSE cm.mapped_kind END AS kind,
			CASE WHEN jsonb_exists(o.events, 'mapped') THEN i.subkind ELSE cm.mapped_subkind END AS subkind,
			i.score
		FROM LATERAL (
			SELECT it.kind, it.subkind, it.score
			FROM jsonb_to_recordset(o.events->'items') AS it(kind text, subkind text, score float8)
			WHERE it.score IS NOT NULL
		) i
		LEFT JOIN LATERAL (
			SELECT mapped_kind, mapped_subkind FROM category_map
			WHERE category = v.category AND kind = i.kind AND subkind = i.subkind AND NOT jsonb_exists(o.events, 'mapped')
			LIMIT 1
		) cm ON true
	) m ON true
	WHERE m.kind IS NOT NULL AND m.subkind IS NOT NULL
)
SELECT vendor_id, mapped_kind, mapped_subkind, count(DISTINCT id), round(avg(score)::numeric, 8),
	count(*) FILTER (WHERE score < 6), count(*) FILTER (WHERE score >= 6 AND score < 8),
	count(*) FILTER (WHERE score >= 8)
FROM (
	SELECT id, vendor_id, mapped_kind, mapped_subkind, avg(score) AS score
	FROM mapped GROUP BY 1, 2, 3, 4
) items GROUP BY 1, 2, 3$$ AS packed_items_q \gset

CREATE TEMP VIEW packed_queries AS SELECT * FROM (VALUES ('map', :'packed_map_q'), ('items', :'packed_items_q')) AS q(name, query);
CREATE TEMP TABLE packed_plans AS
SELECT 'initial' AS stage, name, pg_temp.packed_granules(query) AS preagg, pg_temp.derived_same(query) AS parity
FROM packed_queries;
DELETE FROM orders WHERE id = 10;
UPDATE orders SET occurred = occurred + 16, metrics = '{"first":99}',
	events = '{"items":[{"kind":"first","subkind":"one","score":99}]}' WHERE id = 11;
SELECT sift._test_f2_slab_flush('orders_col', part_id, key_lo)
FROM sift._test_f2_partitions('orders_col') \g /dev/null
INSERT INTO packed_plans
SELECT 'dirty', name, pg_temp.packed_granules(query), pg_temp.derived_same(query) FROM packed_queries;
SELECT initial.name, initial.preagg = :base_granules,
	CASE WHEN initial.name = 'map' THEN dirty.preagg = initial.preagg ELSE dirty.preagg = initial.preagg - 1 END,
	initial.parity AND dirty.parity
FROM packed_plans initial JOIN packed_plans dirty USING (name)
WHERE initial.stage = 'initial' AND dirty.stage = 'dirty' ORDER BY 1;
VACUUM (INDEX_CLEANUP ON) orders;
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('orders_map') \g /dev/null
SELECT 'map refresh', value FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('orders_items') \g /dev/null
SELECT 'items refresh', value FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT name, pg_temp.packed_granules(query) = 64, pg_temp.derived_same(query) FROM packed_queries ORDER BY 1;
UPDATE category_map SET mapped_kind = 'updated' WHERE id = 1;
SELECT 'lookup bypass', pg_temp.packed_granules(:'packed_items_q') = 16, pg_temp.derived_same(:'packed_items_q');
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('orders_items') \g /dev/null
SELECT 'lookup refresh', value = 0, pg_temp.packed_granules(:'packed_items_q') = 64, pg_temp.derived_same(:'packed_items_q')
FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT 'packed integrity', pg_temp.derived_clean('orders_col', 'orders_map', 'orders_items');
BEGIN;
REINDEX INDEX orders_col;
SELECT 'stale after base reindex', state FROM sift.status('orders_map');
SELECT 'check after base reindex', count(*) FROM sift.check('orders_map');
ROLLBACK;

SELECT part_gen AS deleted_part_gen FROM sift.parts('orders_col') WHERE dead_rows = 2 \gset
DELETE FROM orders WHERE occurred = DATE '2025-01-01';
VACUUM (INDEX_CLEANUP ON) orders;
SELECT 'base part removed by vacuum', NOT EXISTS (
	SELECT FROM sift.parts('orders_col') WHERE part_gen = :deleted_part_gen);
SELECT 'lag after vacuum', EXISTS (SELECT FROM sift.health('orders_map') WHERE check_name = 'derived_lag');
SELECT 'check after vacuum', count(*) FROM sift.check('orders_map');

DROP TABLE orders, category_map, vendors;
DROP VIEW event_io;
DROP TABLE events, items, org_members, samples;
DROP SCHEMA derived_scale_bounds;
DROP EXTENSION pg_sift_test;
