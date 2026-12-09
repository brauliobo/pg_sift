\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
CREATE SCHEMA derived_scope_measures;
SET search_path = derived_scope_measures, public;
SET sift.agg_force = on;
CREATE TABLE gm_ts_10f (
	group_id int NOT NULL,
	entity_id int NOT NULL,
	deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX gm_ts_10f_active ON gm_ts_10f (entity_id, group_id) WHERE deleted_at IS NULL;
CREATE INDEX gm_ts_10f_journal ON gm_ts_10f USING sift_col (entity_id, group_id)
	WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;

INSERT INTO gm_ts_10f VALUES
	(10, 1, NULL), (10, 2, NULL), (10, 3, NULL),
	(20, 3, NULL), (20, 4, NULL),
	(30, 5, NULL),
	(40, 999, NULL);

CREATE TABLE facts_ts_10f (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	src_id int NOT NULL,
	seg text,
	event_date date NOT NULL,
	deleted_at timestamp,
	doc jsonb NOT NULL,
	metrics jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO facts_ts_10f
SELECT
	g,
	1 + ((g - 1) % 5),
	1 + ((g - 1) % 3),
	CASE WHEN g % 37 = 0 THEN NULL WHEN g % 2 = 0 THEN 's0' ELSE 's1' END,
	DATE '2025-01-01' + ((g * 7) % 360),
	CASE WHEN g % 100 = 0 THEN TIMESTAMP '2025-06-01 00:00:00' ELSE NULL END,
	jsonb_build_object(
		'lang', (ARRAY['en', 'es', 'fr'])[1 + (g % 3)],
		'items', CASE
			WHEN g % 120 = 0 THEN '[]'::jsonb
			WHEN g % 41 = 0 THEN jsonb_build_array(
				jsonb_build_object('pol', 'pos', 'score', NULL),
				jsonb_build_object('pol', 'neg', 'score', round((4.0 + (g % 6))::numeric, 1))
			)
			ELSE jsonb_build_array(
				jsonb_build_object('pol', CASE WHEN g % 43 <> 0 THEN (ARRAY['pos', 'neg', 'neu'])[1 + g % 3] END,
				                   'score', round((4.5 + (g % 6))::numeric, 1)),
				jsonb_build_object('pol', CASE WHEN g % 43 <> 0 THEN (ARRAY['pos', 'neg', 'neu'])[1 + (g + 1) % 3] END,
				                   'score', round((5.5 + (g % 5))::numeric, 1))
			)
		END
	),
	jsonb_build_object('overall', 5 + g % 6)
FROM generate_series(1, 6000) g;

VACUUM (FREEZE, ANALYZE) gm_ts_10f, facts_ts_10f;

CREATE INDEX facts_base ON facts_ts_10f USING sift_col
	(entity_id, event_date, src_id, seg, id, deleted_at, doc, metrics)
WITH (key_order = 'entity_id, event_date', preagg = 'basic', paths = 'doc.items[]{pol astext, score float8}, metrics.* float8',
	track_changes = 'ctid');
CREATE INDEX facts_map ON facts_ts_10f USING sift_scope (entity_id, event_date)
WITH (pairs = 'gm_ts_10f(entity_id, group_id) using gm_ts_10f_active',
	measures = 'src_id: [1, 2], metrics.*: [6, 8]') WHERE deleted_at IS NULL;
CREATE INDEX facts_list ON facts_ts_10f USING sift_scope (entity_id, event_date)
WITH (pairs = 'gm_ts_10f(entity_id, group_id) using gm_ts_10f_active',
	measures = 'doc.items[].score: [6, 8]') WHERE deleted_at IS NULL;
SELECT $q$
	SELECT count(s.avg_score)
	FROM (
		SELECT f.id, avg(it.score) AS avg_score
		FROM facts_ts_10f f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id
	) s
$q$ AS count_scores \gset
SELECT $$SELECT count(*) FILTER (WHERE (metrics->>'overall')::float8 < 6),
	count(*) FILTER (WHERE (metrics->>'overall')::float8 >= 8), count(*) FILTER (WHERE src_id >= 2)
	FROM facts_ts_10f WHERE deleted_at IS NULL AND entity_id IN
	(SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)$$ AS cuts_q \gset
SELECT 'list', pg_temp.derived_same(:'count_scores'),
	jsonb_path_exists(pg_temp.derived_plan(:'count_scores'), '$.**."Scope Source" ? (@ == "Stored summary")');
SELECT 'cuts', pg_temp.derived_same(:'cuts_q'),
	jsonb_path_exists(pg_temp.derived_plan(:'cuts_q'), '$.**."Scope Source" ? (@ == "Stored summary")');
SELECT pg_relation_filenode('facts_list') AS list_file, pg_relation_filenode('facts_base') AS base_file \gset
DROP INDEX facts_map;
CREATE INDEX facts_map ON facts_ts_10f USING sift_scope (entity_id, event_date)
WITH (pairs = 'gm_ts_10f(entity_id, group_id) using gm_ts_10f_active',
	measures = 'src_id: [1, 2], metrics.*: [5, 8]') WHERE deleted_at IS NULL;
SELECT 'independent cuts', pg_relation_filenode('facts_list') = :list_file, pg_relation_filenode('facts_base') = :base_file,
	pg_temp.derived_same(:'count_scores'), pg_temp.derived_clean('facts_base', 'facts_list', 'facts_map');
DROP TABLE facts_ts_10f, gm_ts_10f;
DROP SCHEMA derived_scope_measures;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
