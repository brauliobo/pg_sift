-- Rows of an L0 slab whose JSONB dim value is not of the shredded type (a number where text is shredded, a scalar dim or a flag of an array of objects): the slab
-- cannot be folded into the cubes, so the read takes the join; the second read, which finds the slab in the backend cache, checks the same dims and gives the same answer.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';
\ir test/common/sql/agg/scope/same.sql

CREATE TABLE entity_groups (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups SELECT e, 1 + (e - 1) / 30 FROM generate_series(1, 120) e;
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date timestamp NOT NULL, amount float8, analysis jsonb, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 1 + i % 120, TIMESTAMP '2025-01-01' + ((i - 1) / 4000) * interval '1 month' + (i % 4000) * interval '10 seconds', (i % 41) * 0.5,
	jsonb_build_object('lang', (ARRAY['en', 'es', 'fr', 'de'])[1 + i % 4]), jsonb_build_array(jsonb_build_object('kind', (ARRAY['mgr', 'ops', 'dev'])[1 + i % 3]))
	FROM generate_series(1, 12000) i;
CREATE INDEX facts_scope ON facts USING sift_col (id, entity_id, event_date, amount, analysis, items)
	WITH (key_order = 'entity_id, event_date', paths = 'analysis.lang text, items[]{kind text}', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid');
ANALYZE entity_groups, facts;

\set q_lang 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 3 AND f.analysis->>''lang'' = ''en'''
\set q_by_lang 'SELECT f.analysis->>''lang'', count(*) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 3 GROUP BY 1'
\set q_flags 'SELECT count(*), count(*) FILTER (WHERE jsonb_path_exists(f.items, ''$[*] ? (@.kind == "mgr")'')) AS n_mgr FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 3'
SELECT scope_same(:'q_lang');
SELECT scope_same(:'q_by_lang');
SELECT scope_same(:'q_flags');

-- an L0 slab of rows for the entities of group 3: the language of some is a number
INSERT INTO facts SELECT 20000 + i, 61 + i % 30, TIMESTAMP '2025-04-01' + i * interval '1 hour', i,
	CASE WHEN i % 3 = 0 THEN jsonb_build_object('lang', 7) ELSE jsonb_build_object('lang', 'en') END, jsonb_build_array(jsonb_build_object('kind', 'mgr'))
	FROM generate_series(1, 40) i;
SELECT scope_same(:'q_lang');
SELECT scope_same(:'q_lang');
SELECT scope_same(:'q_by_lang');
SELECT scope_same(:'q_by_lang');
SELECT scope_same(:'q_flags');

-- a second L0 slab whose languages are all text: the kind of an item of some is a number
INSERT INTO facts SELECT 21000 + i, 61 + i % 30, TIMESTAMP '2025-05-01' + i * interval '1 hour', i, jsonb_build_object('lang', 'en'),
	CASE WHEN i % 3 = 0 THEN jsonb_build_array(jsonb_build_object('kind', 5)) ELSE jsonb_build_array(jsonb_build_object('kind', 'mgr')) END
	FROM generate_series(1, 40) i;
SELECT scope_same(:'q_flags');
SELECT scope_same(:'q_flags');
SELECT scope_same(:'q_lang');
SELECT scope_same(:'q_lang');

DROP FUNCTION scope_same;
DROP TABLE facts, entity_groups;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
