-- the shapes of col/list_dir on the indexes of the format the session creates (sift.test_create_format1)
CREATE FUNCTION gen(a int, b int) RETURNS TABLE(id int, doc jsonb) LANGUAGE sql AS $$
	SELECT i, jsonb_strip_nulls(jsonb_build_object('tags', CASE WHEN i % 13 = 0 THEN NULL::jsonb WHEN i % 17 = 0 THEN '[]'::jsonb WHEN i % 19 = 0 THEN '["t1", null, "u1", "t1"]'::jsonb
	                                          ELSE jsonb_build_array('t' || i % 500, 'u' || i % 3, 'w' || i % 1000) END,
	                             'ids', CASE WHEN i % 11 = 0 THEN NULL::jsonb WHEN i % 23 = 0 THEN '[]'::jsonb WHEN i % 29 = 0 THEN '[1, null, 7]'::jsonb
	                                         ELSE jsonb_build_array(i % 400, i % 5 + 1000, i % 7 + 2000) END))
	FROM generate_series(a, b) i $$;
CREATE TABLE ld (id int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO ld SELECT * FROM gen(1, 30000);
CREATE INDEX ld_col ON ld USING sift_col (id, doc) WITH (paths = 'doc.tags[] text, doc.ids[] int4');
VACUUM (FREEZE, ANALYZE) ld;
SELECT sift.col_verify('ld_col', true);

CREATE FUNCTION chk(q text) RETURNS text LANGUAGE sql AS $$ SELECT sift_helpers.agg_check_outcome(q) $$;

CREATE FUNCTION shapes(tag text, t text) RETURNS TABLE(shape text, result text) LANGUAGE sql AS $$
	SELECT tag || ' ' || s.name, chk(format(s.q, t)) FROM (VALUES
		('rare', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE doc @> '{"tags": ["t7"]}'$q$),
		('common', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE doc @> '{"tags": ["u1"]}'$q$),
		('two', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE doc @> '{"tags": ["t7", "u1"]}'$q$),
		('absent', $q$SELECT count(*) AS c FROM %1$I WHERE doc @> '{"tags": ["zz"]}'$q$),
		('exists', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE EXISTS (SELECT 1 FROM jsonb_array_elements_text(doc->'tags') e WHERE e = 'w5')$q$),
		('exists in', $q$SELECT count(*) AS c FROM %1$I WHERE EXISTS (SELECT 1 FROM jsonb_array_elements_text(doc->'tags') e WHERE e IN ('t7', 'w999', 'zz'))$q$),
		('not exists', $q$SELECT count(*) AS c FROM %1$I WHERE NOT EXISTS (SELECT 1 FROM jsonb_array_elements_text(doc->'tags') e WHERE e = 'u2')$q$),
		('null element', $q$SELECT count(*) AS c FROM %1$I WHERE doc @> '{"tags": ["t1"]}' AND id %% 19 = 0$q$),
		('group', $q$SELECT doc->'tags'->>1 AS u, count(*) AS c FROM %1$I WHERE doc @> '{"tags": ["t7"]}' GROUP BY 1$q$),
		('int contains', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE doc @> '{"ids": [7]}'$q$),
		('int two', $q$SELECT count(*) AS c FROM %1$I WHERE doc @> '{"ids": [7, 2003]}'$q$),
		('int exists', $q$SELECT count(*) AS c FROM %1$I WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(doc->'ids') e WHERE CASE WHEN jsonb_typeof(e) = 'number' THEN (e)::int END = 2004)$q$),
		('int null element', $q$SELECT count(*) AS c FROM %1$I WHERE doc @> '{"ids": [1]}'$q$)) s(name, q) $$;

SELECT * FROM shapes('built', 'ld');
INSERT INTO ld SELECT * FROM gen(30001, 34000);
SELECT * FROM shapes('insert', 'ld');
UPDATE ld SET doc = jsonb_build_object('tags', jsonb_build_array('t7', 't' || id % 500), 'ids', jsonb_build_array(7, id % 400)) WHERE id % 11 = 0;
SELECT * FROM shapes('update', 'ld');
DELETE FROM ld WHERE id % 7 = 0;
SELECT * FROM shapes('delete', 'ld');
SELECT sift.col_verify('ld_col', true);
VACUUM ld;
SELECT * FROM shapes('vacuum', 'ld');
SELECT CASE WHEN current_setting('sift.test_create_format1')::bool THEN n > 0 ELSE n <= 1 END AS merge_ok
FROM sift.col_merge('ld_col', true) AS n;
SELECT * FROM shapes('merge', 'ld');
INSERT INTO ld SELECT * FROM gen(40001, 44000);
SELECT sift.col_merge('ld_col', true) > 0 AS merged;
SELECT * FROM shapes('merge2', 'ld');
SELECT sift.col_verify('ld_col', true);
REINDEX INDEX ld_col;
SELECT * FROM shapes('reindex', 'ld');

-- the integers and strings of lists that hold other JSON values, nulls and no list at all: a row the leaves cannot hold is decided by its heap row
CREATE TABLE lo (id int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO lo SELECT i, (CASE i % 12 WHEN 0 THEN '{"ids": [7.0, 1], "tags": ["7"]}' WHEN 1 THEN '{"ids": ["7", 2], "tags": [7]}' WHEN 2 THEN '{"ids": [1.5, 7]}' WHEN 3 THEN '{"ids": [null], "tags": [null]}'
	WHEN 4 THEN '{"ids": 7, "tags": "t3"}' WHEN 5 THEN '{"ids": [9999999999, 7]}' WHEN 6 THEN '{"ids": [[7]], "tags": [["t3"]]}' WHEN 7 THEN '{"ids": [{"a": 7}]}' WHEN 8 THEN '{"x": 1}'
	WHEN 9 THEN '[1]' WHEN 10 THEN NULL ELSE jsonb_build_object('ids', jsonb_build_array(i % 50, 7, -3), 'tags', jsonb_build_array('t' || i % 9, '7')) END)::jsonb
FROM generate_series(1, 30000) i;
CREATE INDEX lo_col ON lo USING sift_col (id, doc) WITH (paths = 'doc.tags[] text, doc.ids[] int4');
VACUUM (FREEZE, ANALYZE) lo;
SELECT s.name, chk(s.q) FROM (VALUES
	('int', $q$SELECT count(*) AS c, sum(id) AS s FROM lo WHERE doc @> '{"ids": [7]}'$q$),
	('int two', $q$SELECT count(*) AS c FROM lo WHERE doc @> '{"ids": [7, -3]}'$q$),
	('int out of range', $q$SELECT count(*) AS c FROM lo WHERE doc @> '{"ids": [9999999999]}'$q$),
	('int not true', $q$SELECT count(*) AS c FROM lo WHERE (doc @> '{"ids": [7]}') IS NOT TRUE$q$),
	('int filter', $q$SELECT count(*) FILTER (WHERE doc @> '{"ids": [7]}') AS a, count(*) AS c FROM lo$q$),
	('int or', $q$SELECT count(*) AS c FROM lo WHERE doc @> '{"ids": [7]}' OR id < 10$q$),
	('text number', $q$SELECT count(*) AS c FROM lo WHERE doc @> '{"tags": ["7"]}'$q$),
	('exists', $q$SELECT count(*) AS c FROM lo WHERE EXISTS (SELECT 1 FROM jsonb_array_elements_text(doc->'tags') e WHERE e = 't3')$q$),
	('not exists', $q$SELECT count(*) AS c FROM lo WHERE NOT EXISTS (SELECT 1 FROM jsonb_array_elements_text(doc->'tags') e WHERE e = 't3')$q$),
	('exists lists', $q$SELECT count(*) AS c, sum(id) AS s FROM lo WHERE id % 12 <> 4 AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(doc->'tags') e WHERE e = 't3')$q$),
	('exists number', $q$SELECT count(*) AS c FROM lo WHERE id % 12 <> 4 AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(doc->'tags') e WHERE e = '7')$q$)) s(name, q);
DROP TABLE lo;

-- a value only the rows whose list the leaves cannot hold have (8888.0, a JSON null list) rules out no granule of theirs: the heap decides them, an EXISTS raises as PostgreSQL does
CREATE TABLE la (id int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO la SELECT i, (CASE WHEN i % 5000 = 1 THEN '{"ids": [8888.0], "tags": ["t1"]}' WHEN i = 29999 THEN '{"tags": null}'
	ELSE jsonb_build_object('ids', jsonb_build_array(i % 50), 'tags', jsonb_build_array('t' || i % 9)) END)::jsonb FROM generate_series(1, 30000) i;
CREATE INDEX la_col ON la USING sift_col (id, doc) WITH (paths = 'doc.tags[] text, doc.ids[] int4');
VACUUM (FREEZE, ANALYZE) la;
SELECT s.name, chk(s.q) FROM (VALUES
	('int overflow only', $q$SELECT count(*) AS c, sum(id) AS s FROM la WHERE doc @> '{"ids": [8888]}'$q$),
	('absent', $q$SELECT count(*) AS c FROM la WHERE doc @> '{"tags": ["zz"]}'$q$),
	('exists null list', $q$SELECT count(*) AS c FROM la WHERE EXISTS (SELECT 1 FROM jsonb_array_elements_text(doc->'tags') e WHERE e = 'zz')$q$)) s(name, q);
DROP TABLE la;

-- a value no element of the list holds rules every granule out unread
CREATE FUNCTION reads(q text) RETURNS TABLE(scanned int, pruned boolean) LANGUAGE sql AS $$
	SELECT (regexp_match(g, '(\d+) scanned'))[1]::int, g ~ '[1-9][0-9]* pruned by (zone map|skip index|dictionary)' FROM sift_helpers.plan_granules_lines(q) g $$;
SELECT * FROM reads($q$SELECT count(*) FROM ld WHERE doc @> '{"tags": ["zz"]}'$q$);
DROP TABLE ld;
DROP FUNCTION gen(int, int), chk(text), shapes(text, text), reads(text);
