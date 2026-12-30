-- Filters on the elements and on the row of an unnested array, map and typed list: fewer matches than a batch, text equality in the default and other collations, casts of elements
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/core/twins.sql
SET sift.test_limits = 'f2_granule_rows=256';
CREATE COLLATION fold (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE items (id int, k1 int, tag text, tag_c text COLLATE "C", tag_f text COLLATE fold, doc jsonb, props jsonb, codes text[]);
INSERT INTO items SELECT i, i % 9, 'T' || i % 6, 't' || i % 6, CASE WHEN i % 2 = 0 THEN 'Ab' ELSE 'aB' END || i % 3,
	CASE WHEN i % 41 = 0 THEN NULL WHEN i % 43 = 0 THEN '[]' ELSE (SELECT jsonb_agg(jsonb_build_object('a', 'e' || (i + j) % 5, 'x', (i * j) % 7, 'y', (i % 8) / 4.0)) FROM generate_series(1, 1 + i % 4) j) END,
	jsonb_build_object('p1', i % 11, 'p2', (i % 6) / 2.0, 'p' || 3 + i % 3, 1), ARRAY['c' || i % 4, 'c' || i % 7] FROM generate_series(1, 1200) i;
SELECT twin_make('items', $$key_order = 'id', paths = 'doc[]{a text, x int4, y float8}, props.* float8'$$, 'id, k1, tag, tag_c, tag_f, doc, props, codes');
ANALYZE items;
SELECT w, twin('SELECT e.a, count(*), sum(e.x), min(t.id) FROM items@ t, jsonb_to_recordset(t.doc) AS e(a text, x int, y float8) WHERE ' || w || ' GROUP BY e.a', true) AS records,
	twin('SELECT t.k1, count(*), count(DISTINCT t.id) FROM items@ t, jsonb_array_elements(t.doc) AS e WHERE ' || replace(replace(replace(w, 'e.a', '(e->>''a'')'), 'e.x', '(e->>''x'')::int'), 'e.y', '(e->>''y'')::float8') || ' GROUP BY 1', true) AS elements
FROM unnest(ARRAY['e.a = ''e1''', 'e.a = ''none''', 'e.a = ''E1''', 'e.a = ''e1'' COLLATE "C"', 'e.a <> ''e1''', 'e.a IN (''e1'', ''e4'')', 'e.x = 3', 'e.y = 0.25', 'e.x > 2 AND e.y < 1 AND e.a = ''e2''', 't.tag = ''T3''', 't.tag_c = ''t3''',
	't.tag_f = ''ab1''', 't.id = 17', 't.id IN (17, 900) AND e.x >= 0', 't.k1 = 4 AND e.a = ''e0'' AND t.tag = ''T1''', 't.k1 = 100 AND e.a = ''e0''', 'e.a = t.tag', 'e.x = 1 OR e.a = ''e3''']) w;
SELECT w, twin('SELECT m.key, count(*), sum(m.value::float8) FROM items@ t, jsonb_each_text(t.props) AS m WHERE ' || w || ' GROUP BY 1', true)
FROM unnest(ARRAY['true', 'm.key = ''p1''', 'm.key = ''P1''', 'm.key IN (''p2'', ''p4'')', 'm.key = ''p1'' AND t.k1 = 3', '(t.props->>''p2'')::float8 = 1.5', '(t.props->>''p2'')::float8 = 1.5 AND t.id < 40', '(t.props->>''p1'')::float8 = 10 AND m.key <> ''p1''',
	't.tag = ''T2'' AND m.value = ''1''', '(t.props->>''p9'') IS NULL AND t.id = 3']) w;
SELECT w, twin('SELECT c, count(*), sum(t.k1) FROM items@ t, unnest(t.codes) AS c WHERE ' || w || ' GROUP BY 1', true) FROM unnest(ARRAY['true', 'c = ''c3''', 'c <> ''c3'' AND t.k1 = 2', '''c5'' = ANY (t.codes)', 'c = ''zz''']) w;
SELECT w, twin('SELECT count(*), sum(k1), min(tag_f) FROM items@ WHERE ' || w) FROM unnest(ARRAY['tag = ''T3''', 'tag = ''t3''', 'tag_c = ''t3''', 'tag_f = ''ab1''', 'tag_f = ''AB1''', 'tag_f IN (''ab1'', ''zz'')', 'tag COLLATE fold = ''t3''', 'tag_f COLLATE "C" = ''Ab1''']) w;
CREATE TABLE facts (id int, member_id int, day date, props jsonb);
INSERT INTO facts SELECT i, i, DATE '2025-01-01' + i % 3, jsonb_build_object('p1', 10 + i % 2, 'p2', 3) FROM generate_series(1, 700) i;
SELECT twin_make('facts', $$key_order = 'member_id, day', paths = 'props.* float8'$$);
CREATE TABLE members (id int PRIMARY KEY);
INSERT INTO members SELECT i FROM generate_series(1, 9) i;
ANALYZE facts, members;
SELECT w, twin('SELECT p.period, e.key, count(*), sum(e.value::float8) FROM facts@ t JOIN members m ON m.id = t.member_id JOIN (VALUES (''cur'', daterange(''2025-01-01'', ''2026-01-01'')), (''prev'', daterange(''2024-01-01'', ''2025-01-01''))) p(period, days) ON t.day <@ p.days
	CROSS JOIN LATERAL jsonb_each(t.props) e WHERE ' || w || ' GROUP BY 1, 2', true) FROM unnest(ARRAY['true', '(t.props->>''p1'')::float8 = 10', '(t.props->>''p1'')::float8 = 10 AND (t.props->>''p2'')::float8 = 3', '(t.props->>''p1'')::float8 = 10 AND t.id > 3', '(t.props->>''p1'')::float8 = 12']) w;
DROP TABLE items, items_f1, items_f2, facts, facts_f1, facts_f2, members;
DROP COLLATION fold;
DROP FUNCTION twin_name(text, text), twin_run(text, text[]), twin_changed(text[]), twin(text, bool, text[]), twin_answer(text, bool), twin_make(text, text, text), twin_sift(bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
