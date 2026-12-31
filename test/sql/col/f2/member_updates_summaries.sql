-- Summaries refreshed after an update that changes how many members the documents of built rows have: what is stored must be what the heap gives.
\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
CREATE SCHEMA member_updates_summaries;
SET search_path = member_updates_summaries, public;
SET sift.agg_force = on;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE pairs (group_id int NOT NULL, entity_id int NOT NULL, deleted_at timestamp) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX pairs_active ON pairs (entity_id, group_id) WHERE deleted_at IS NULL;
CREATE INDEX pairs_journal ON pairs USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;
INSERT INTO pairs VALUES (10, 1), (10, 2), (10, 3), (20, 3), (20, 4), (30, 5);

CREATE FUNCTION metrics(i int, version int) RETURNS jsonb LANGUAGE sql IMMUTABLE AS $$
	SELECT coalesce(jsonb_object_agg(name, 1 + (i + version + n) % 9), '{}')
	FROM unnest(ARRAY['clean', 'overall', 'price', 'staff']) WITH ORDINALITY k(name, n) WHERE (i + version) % (n + 1) <> 0 $$;
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, deleted_at timestamp, metrics jsonb) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 1 + i % 5, DATE '2025-01-01' + (i * 7) % 360, NULL, metrics(i, 0) FROM generate_series(1, 6000) i;
VACUUM (FREEZE, ANALYZE) pairs, facts;
CREATE INDEX facts_base ON facts USING sift_col (entity_id, event_date, id, deleted_at, metrics)
	WITH (key_order = 'entity_id, event_date', preagg = 'basic', paths = 'metrics.* float8', track_changes = 'ctid');
CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, event_date)
	WITH (pairs = 'pairs(entity_id, group_id) using pairs_active', measures = 'metrics.*: [4, 7]') WHERE deleted_at IS NULL;
CREATE INDEX facts_sums ON facts USING sift_preagg (entity_id)
	WITH (base = 'facts_base', unnest = 'metrics.*', measures = 'avg(value), count(value), count(distinct id)', granularity = 'granule', refresh = 'manual');

SELECT $$SELECT count(*) FILTER (WHERE (metrics->>'overall')::float8 < 4), count(*) FILTER (WHERE (metrics->>'overall')::float8 >= 7),
	count(*) FILTER (WHERE (metrics->>'staff')::float8 >= 7) FROM facts WHERE deleted_at IS NULL
	AND entity_id IN (SELECT entity_id FROM pairs WHERE deleted_at IS NULL AND group_id = 10)$$ AS cuts \gset
SELECT $$SELECT entity_id, k.key, count(*), count(DISTINCT id), round(sum(k.value::float8)::numeric, 4)
	FROM facts, jsonb_each_text(metrics) k GROUP BY 1, 2$$ AS sums \gset
SELECT $$SELECT entity_id, count(metrics->>'overall'), sum((metrics->>'price')::float8) FROM facts GROUP BY entity_id$$ AS members \gset
PREPARE state(text) AS SELECT $1, 'cuts', pg_temp.derived_same(:'cuts'), jsonb_path_exists(pg_temp.derived_plan(:'cuts'), '$.**."Scope Source" ? (@ == "Stored summary")'),
	'sums', pg_temp.derived_same(:'sums'), 'members', pg_temp.derived_same(:'members');
EXECUTE state('built');

UPDATE facts SET metrics = metrics(id, 1) WHERE id % 40 = 0;
EXECUTE state('updated');
SELECT 'refresh', (sift.maintain('facts_scope')).status, (sift.maintain('facts_sums')).status;
EXECUTE state('refreshed');
UPDATE facts SET metrics = metrics || '{"new": 8, "zone": 2, "extra": 3, "more": 4, "other": 5}' WHERE id % 50 = 0;
SELECT 'refresh', (sift.maintain('facts_scope')).status, (sift.maintain('facts_sums')).status;
EXECUTE state('refreshed again');
REINDEX INDEX facts_base;
SELECT 'refresh', (sift.maintain('facts_scope')).status, (sift.maintain('facts_sums')).status;
EXECUTE state('base rebuilt');
SELECT 'clean', pg_temp.derived_clean('facts_base', 'facts_scope', 'facts_sums');
DROP TABLE facts, pairs;
DROP FUNCTION metrics(int, int);
DROP SCHEMA member_updates_summaries;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
