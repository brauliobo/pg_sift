\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE SCHEMA derived_scope_incremental;
SET search_path = derived_scope_incremental, public;
CREATE TABLE dim_entities (entity_id int, group_id int, PRIMARY KEY (entity_id, group_id));
INSERT INTO dim_entities SELECT i, i % 32 FROM generate_series(1, 128) i;
CREATE TABLE facts (entity_id int, event_date date, body text, metrics jsonb);
INSERT INTO facts SELECT i % 128 + 1, date '2025-01-01' + i % 90, 'v' || i % 80,
	jsonb_build_object('x', i % 9) FROM generate_series(1, 8192) i;
VACUUM (FREEZE, ANALYZE) facts, dim_entities;
CREATE TABLE dim_mappings USING sift_table AS SELECT entity_id, event_date, entity_id AS score FROM facts;
VACUUM (FREEZE, ANALYZE) dim_mappings;
CREATE INDEX mappings_scope ON dim_mappings USING sift_scope (entity_id, event_date)
	WITH (pairs = 'dim_entities(entity_id, group_id)', measures = 'score', refresh = 'manual');
SELECT $$SELECT count(*), sum(score) FROM dim_mappings WHERE entity_id IN
	(SELECT entity_id FROM dim_entities WHERE group_id = 1)$$ AS hot \gset
CREATE TEMP TABLE original AS SELECT part_gen FROM sift.parts('mappings_scope');
INSERT INTO dim_mappings VALUES (1, date '2025-01-01', 999);
SELECT * FROM sift.maintain('mappings_scope') \gset
SELECT 'hot', EXISTS (SELECT FROM sift.parts('mappings_scope') JOIN original USING (part_gen)),
	pg_temp.derived_same(:'hot'), pg_temp.derived_uses(pg_temp.derived_plan(:'hot'), 'mappings_scope');
DROP TABLE dim_mappings;
CREATE INDEX facts_base ON facts USING sift_col (entity_id, event_date, body, metrics)
	WITH (key_order = 'entity_id, event_date', paths = 'metrics.* float8', track_changes = 'ctid');
CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, event_date)
	WITH (pairs = 'dim_entities(entity_id, group_id)', dims = 'body', measures = 'metrics.*');
SELECT $$SELECT body, count(*), sum((metrics->>'x')::float8) FROM facts WHERE entity_id IN
	(SELECT entity_id FROM dim_entities WHERE group_id = 1) GROUP BY body$$ AS q \gset
SELECT 'baseline', pg_temp.derived_same(:'q'), pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'facts_scope');
SELECT $$SELECT group_id, count(*), sum((metrics->>'x')::float8) FROM facts JOIN dim_entities USING (entity_id)
	GROUP BY group_id$$ AS groups_q \gset
SELECT 'groups', pg_temp.derived_same(:'groups_q'), pg_temp.derived_uses(pg_temp.derived_plan(:'groups_q'), 'facts_scope');
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
DELETE FROM dim_entities WHERE entity_id = 1;
INSERT INTO dim_entities VALUES (1, 1);
SELECT * FROM sift.maintain('facts_scope') \gset
SELECT manifest_version AS restamped FROM sift._test_f2_meta('facts_scope') \gset
SELECT * FROM sift.maintain('facts_scope') \gset
SELECT 'unchanged', s.parts = 0 AND s.full = 0 AND m.manifest_version = :restamped, pg_temp.derived_same(:'q')
FROM sift._test_f2_meta('facts_scope') m, sift._test_f2_scope_build_stats(false) s;
CREATE FUNCTION pg_temp.budgeted_step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';
INSERT INTO facts VALUES (1, date '2025-01-01', 'v80', '{"x":7}');
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT * FROM pg_temp.budgeted_step('facts_scope', 10, 0) \gset
SELECT 'small', s.parts = 0, s.full = 0, pg_temp.derived_same(:'q') FROM sift._test_f2_scope_build_stats(false) s;
INSERT INTO facts SELECT 1, date '2025-01-02', 'v81', '{"y":5}' FROM generate_series(1, 200);
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab;
SELECT count(*) FROM sift._test_mem_highwater(true) \gset
UPDATE dim_entities SET group_id = 1 WHERE entity_id = 2;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT * FROM sift.maintain('facts_scope') \gset
SELECT 'indexed edits', NOT EXISTS (SELECT FROM sift._test_mem_highwater() WHERE scope = 'scope pair map' AND begins > 0);
SELECT replace(:'q', '''x''', '''y''') AS added \gset
SELECT 'append', s.full = 0, pg_temp.derived_same(:'q'), pg_temp.derived_same(:'added'),
	pg_temp.derived_uses(pg_temp.derived_plan(:'added'), 'facts_scope'), pg_temp.derived_clean('facts_scope')
FROM sift._test_f2_scope_build_stats(false) s;
SELECT reused_hot_hits FROM sift._test_f2_scope_pack_stats(true) \gset
SELECT pg_temp.derived_same(:'groups_q') AS matches \gset
SELECT 'warm', reused_hot_hits > 0, :'matches'::bool FROM sift._test_f2_scope_pack_stats(false);
SELECT 'visits', count(*) = 9 AND bool_and(CASE WHEN resource_id = 'f2s_merge_pairs.visits' THEN backend_visits = 0 ELSE backend_visits > 0 END),
	max(backend_visits) FILTER (WHERE resource_id = 'str_dim_scan.visits') = 2
FROM sift._test_phases()
WHERE phase_id = 'scope.refresh.incremental' AND unit = 'count' AND resource_id IN (
	'scope_cow_read.visits', 'span_index.visits', 'f2s_dims_append.visits', 'str_dim_scan.visits',
	'finish_maps_pick.visits', 'map_key.visits', 'f2s_maps_append.visits', 'f2s_merge_pairs.visits', 'canon_plan_of.visits');
WITH gens AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level > 0)
SELECT done FROM gens, sift._test_f2_compact('facts_base', 1, NULL, gens.ids);
SELECT sift._test_maint_workers_hold(64) > 0 AS held \gset
SELECT enqueued FROM sift._test_maint_rel_stats('facts_scope', true) \gset
SET sift.async_maintenance = on;
SELECT 'replaced', pg_temp.derived_same(:'q');
SELECT 'recovery requested', enqueued > 0 FROM sift._test_maint_rel_stats('facts_scope');
SET sift.async_maintenance = off;
SELECT sift._test_maint_workers_hold(0) \g /dev/null
SELECT * FROM sift.maintain('facts_scope') \gset
SELECT 'recovered', pg_temp.derived_same(:'added'), pg_temp.derived_clean('facts_scope');
DROP TABLE facts, dim_entities;
DROP SCHEMA derived_scope_incremental;
DROP EXTENSION pg_sift_test, pg_sift;
