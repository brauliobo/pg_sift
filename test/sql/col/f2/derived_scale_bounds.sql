\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
\ir test/common/sql/col/f2/derived.sql
CREATE EXTENSION pg_sift_test;
CREATE SCHEMA derived_scale_bounds;
SET search_path = derived_scale_bounds, public;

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
	sum(preagg_bytes) > 0 AND sum(preagg_bytes) * 1000 <= pg_relation_size('events_col') * 15
FROM sift.parts('events_col') WHERE kind = 'immutable';

SELECT $$SELECT c03, count(*), sum(amount), sum(c04), sum(c05), sum(c06), sum(c07), sum(c08)
	FROM events GROUP BY c03$$ AS rollup_q \gset
CREATE TEMP TABLE global_plans (mode text PRIMARY KEY, plan jsonb);
SET sift.enable_agg = on;
INSERT INTO global_plans VALUES ('base', pg_temp.derived_plan(:'rollup_q'));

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
INSERT INTO global_plans VALUES ('derived', pg_temp.derived_plan(:'rollup_q'));
WITH buffers AS (
	SELECT mode, plan, sum(value::bigint) AS blocks
	FROM global_plans CROSS JOIN LATERAL jsonb_each_text(plan) AS metric(key, value)
	WHERE key IN ('Shared Hit Blocks', 'Shared Read Blocks', 'Temp Read Blocks', 'Temp Written Blocks')
	GROUP BY mode, plan
)
SELECT 'global rollup', pg_temp.derived_same(:'rollup_q'),
	(derived.plan->>'Actual Rows')::numeric::int = 4,
	(derived.plan->>'Shared Hit Blocks')::int <= 64,
	pg_temp.derived_uses(base.plan, 'events_col'), base.blocks >= 8 * derived.blocks
FROM buffers derived CROSS JOIN buffers base WHERE derived.mode = 'derived' AND base.mode = 'base';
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

DROP VIEW event_io;
DROP TABLE events, items, org_members, samples;
DROP SCHEMA derived_scale_bounds;
DROP EXTENSION pg_sift_test;
