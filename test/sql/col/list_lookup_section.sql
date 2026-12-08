\pset format unaligned
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE t_entities (entity_id int PRIMARY KEY, etype text);
CREATE TABLE t_lmap (
  id int PRIMARY KEY, etype text, cat text, sub text, mapped_cat text, mapped_sub text, scope_ids int[], div_col int DEFAULT 0
);
CREATE TABLE t_facts (id int PRIMARY KEY, entity_id int, event_date date, doc jsonb);
CREATE INDEX t_lmap_key ON t_lmap (etype, cat, sub);
INSERT INTO t_entities VALUES (1, 'a');
INSERT INTO t_lmap VALUES
  (1, 'a', 'x', 'a', 'z', 'a', NULL),
  (2, 'a', 'y', 'b', 'z', 'b', '{}'),
  (3, 'a', 'x', 'a', 'ignored', 'a', '{1}'),
  (4, 'a', 'x', 'a', NULL, 'a', '{}');

\set paths 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}'
SELECT $$doc.items: entity_id -> t_entities(entity_id, etype) | t_lmap(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL bypass doc.mapped$$ AS lookup \gset
SET sift.test_create_format1 = on;
CREATE INDEX t_missing ON t_facts USING sift_col (id, entity_id, event_date, doc)
  WITH (paths = :'paths', list_lookup = :'lookup');
SET sift.test_create_format1 = off;
CREATE INDEX CONCURRENTLY t_missing ON t_facts USING sift_col (id, entity_id, event_date, doc)
  WITH (paths = :'paths', list_lookup = :'lookup');
SELECT NOT indisvalid AND NOT indisready AND pg_relation_size(indexrelid) = 0 AS empty_invalid
FROM pg_index WHERE indexrelid = 't_missing'::regclass;
ALTER INDEX IF EXISTS t_missing SET (track_changes = 'off');
DROP INDEX CONCURRENTLY t_missing;

CREATE INDEX t_entities_journal ON t_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX t_lmap_journal ON t_lmap USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX t_bad ON t_facts USING sift_col (id, entity_id, event_date, doc)
  WITH (paths = :'paths', list_lookup = 'doc.items: bad -> t_entities(entity_id, etype) | t_lmap(etype, cat=cat) -> (mapped_cat)');
CREATE INDEX t_bad ON t_facts USING sift_col (id, entity_id, event_date, doc)
  WITH (paths = :'paths', list_lookup = 'doc.items: entity_id -> t_entities(entity_id, etype) | t_lmap(etype, cat=cat) -> (mapped_cat) where random() > 0');

SELECT replace(:'lookup', 'COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[]', '1 / div_col > 0') AS raising_lookup \gset
CREATE INDEX t_bad ON t_facts USING sift_col (id, entity_id, event_date, doc)
  WITH (paths = :'paths', list_lookup = :'raising_lookup');

SELECT replace(:'lookup', ' AND mapped_cat IS NOT NULL', ' AND 1 / 0 = 0') AS constant_division \gset
CREATE INDEX t_bad ON t_facts USING sift_col (id, entity_id, event_date, doc)
  WITH (paths = :'paths', list_lookup = :'constant_division');
SELECT replace(:'lookup', ' AND mapped_cat IS NOT NULL', ' AND ''bad''::int = 0') AS constant_cast \gset
CREATE INDEX t_bad ON t_facts USING sift_col (id, entity_id, event_date, doc)
  WITH (paths = :'paths', list_lookup = :'constant_cast');

CREATE FUNCTION pg_temp.derived(regclass)
  RETURNS TABLE(cat text, facts bigint, sum_of_avgs double precision, bins int[], current boolean, has_enum boolean)
  AS '$libdir/pg_sift', 'sift_test_derived_list' LANGUAGE C STRICT;

CREATE INDEX t_facts_col ON t_facts USING sift_col (id, entity_id, event_date, doc)
  WITH (paths = :'paths', buckets = 'doc.items[].score: [4, 8]', list_lookup = :'lookup');
SELECT count(*) AS problems FROM sift.check('t_facts_col');
SELECT count(*) AS cells FROM pg_temp.derived('t_facts_col');
ALTER TABLE t_lmap DROP COLUMN mapped_sub;
ALTER TABLE t_lmap DROP COLUMN scope_ids;
ALTER TABLE t_lmap ALTER COLUMN scope_ids TYPE bigint[];
ALTER TABLE t_entities DROP CONSTRAINT t_entities_pkey;
ALTER INDEX t_facts_col SET (list_lookup = :'raising_lookup');
ALTER INDEX t_facts_col SET (list_lookup = :'lookup');
ALTER INDEX t_facts_col SET (list_lookup =
  'doc.items: entity_id -> t_entities(entity_id, bad) | t_lmap(etype, cat=cat) -> (mapped_cat)');
ALTER INDEX t_facts_col RESET (list_lookup);
SELECT count(*) AS parents FROM pg_depend
WHERE classid = 'pg_class'::regclass AND objid = 't_facts_col'::regclass
  AND refclassid = 'pg_class'::regclass AND refobjid IN (
    't_entities'::regclass, 't_lmap'::regclass, 't_entities_journal'::regclass, 't_lmap_journal'::regclass,
    't_entities_pkey'::regclass
  );
ALTER INDEX t_facts_col SET (list_lookup = :'lookup');

CREATE INDEX t_facts_native ON t_facts USING sift_col (id, entity_id, event_date, doc)
  WITH (paths = :'paths', list_lookup = :'lookup') WHERE id::oid <> 't_lmap'::regclass;
ALTER INDEX t_facts_native RESET (list_lookup);
SELECT count(*) AS native_reference FROM pg_depend
WHERE classid = 'pg_class'::regclass AND objid = 't_facts_native'::regclass
  AND refclassid = 'pg_class'::regclass AND refobjid = 't_lmap'::regclass AND refobjsubid = 0;
DROP INDEX t_facts_native;

INSERT INTO t_facts VALUES
  (1, 1, '2024-01-01', '{"items":[{"cat":"x","sub":"a","pol":"p","score":2},{"cat":"y","sub":"b","pol":"n","score":10}]}'),
  (2, 1, '2024-01-01', '{"mapped":null,"items":[{"cat":"b","sub":"c","pol":"p","score":9}]}'),
  (3, 1, '2024-01-01', '{"items":[{"cat":"missing","sub":"a","pol":"p","score":1}]}'),
  (4, 1, '2024-01-01', '{"items":[]}');
INSERT INTO t_facts SELECT i, entity_id, event_date, doc FROM t_facts CROSS JOIN generate_series(5, 36) i WHERE id = 1;
REINDEX INDEX t_facts_col;
SELECT count(*) AS problems FROM sift.check('t_facts_col');
SELECT * FROM pg_temp.derived('t_facts_col') ORDER BY cat;
CREATE EXTENSION pg_sift_test;
SELECT done FROM sift._test_f2_compact('t_facts_col', 1, NULL,
  (SELECT array_agg(part_gen ORDER BY part_gen) FROM sift._test_f2_parts('t_facts_col', 1, NULL)), false, true);
SELECT * FROM pg_temp.derived('t_facts_col') ORDER BY cat;
BEGIN;
ALTER TABLE t_lmap RENAME COLUMN scope_ids TO renamed_scope_ids;
SELECT done FROM sift._test_f2_compact('t_facts_col', 1, NULL,
  (SELECT array_agg(part_gen ORDER BY part_gen) FROM sift._test_f2_parts('t_facts_col', 1, NULL)), false, true);
SELECT count(*) AS cells FROM pg_temp.derived('t_facts_col');
ROLLBACK;
ALTER INDEX t_facts_col SET (preagg = 'off');
SELECT done FROM sift._test_f2_compact('t_facts_col', 1, NULL,
  (SELECT array_agg(part_gen ORDER BY part_gen) FROM sift._test_f2_parts('t_facts_col', 1, NULL)), false, true);
SELECT count(*) AS cells FROM pg_temp.derived('t_facts_col');
ALTER INDEX t_facts_col RESET (preagg);
REINDEX INDEX t_facts_col;
CREATE SCHEMA s_fn;
CREATE FUNCTION s_fn.ok_scope(int[]) RETURNS bool LANGUAGE sql IMMUTABLE
  AS $$ SELECT COALESCE($1, '{}'::int[]) = '{}'::int[] $$;
SELECT replace(:'lookup', 'COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[]',
  's_fn.ok_scope(scope_ids)') AS schema_lookup \gset
ALTER INDEX t_facts_col SET (list_lookup = :'schema_lookup');
REINDEX INDEX t_facts_col;
SELECT count(*) AS cells FROM pg_temp.derived('t_facts_col');

SELECT $query$
SELECT cat, count(DISTINCT id) AS facts, sum(score) AS score
FROM (
  SELECT f.id, CASE WHEN jsonb_exists(f.doc, 'mapped') THEN i.cat ELSE l.mapped_cat END AS cat,
         avg(i.score) AS score
  FROM t_facts f JOIN t_entities e USING (entity_id)
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS i(cat text, sub text, score float8)
  LEFT JOIN (
    SELECT etype, cat, sub, mapped_cat
    FROM t_lmap WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL
  ) l ON l.etype = e.etype AND l.cat = i.cat AND l.sub = i.sub AND NOT jsonb_exists(f.doc, 'mapped')
  WHERE i.score IS NOT NULL
  GROUP BY f.id, 2
) per_fact
GROUP BY cat ORDER BY cat
$query$ AS rollup \gset
SELECT $compact$
SELECT done FROM sift._test_f2_compact('t_facts_col', 1, NULL,
  (SELECT array_agg(part_gen ORDER BY part_gen) FROM sift._test_f2_parts('t_facts_col', 1, NULL)), false, true)
$compact$ AS compact \gset
SET sift.agg_force = on;
SET sift.enable_agg = on;
CREATE FUNCTION s_fn.ok_const(int) RETURNS int LANGUAGE sql IMMUTABLE AS $$ SELECT $1 $$;
SELECT replace(:'lookup', ' AND mapped_cat IS NOT NULL',
  ' AND mapped_cat IS NOT NULL AND s_fn.ok_const(0) = 0') AS const_lookup \gset
ALTER INDEX t_facts_col SET (list_lookup = :'const_lookup');
REINDEX INDEX t_facts_col;
SELECT count(*) AS cells FROM pg_temp.derived('t_facts_col');
BEGIN;
CREATE OR REPLACE FUNCTION s_fn.ok_const(int) RETURNS int LANGUAGE sql IMMUTABLE AS $$ SELECT 1 / $1 $$;
:rollup;
:compact;
SELECT count(*) AS cells FROM pg_temp.derived('t_facts_col');
ROLLBACK;
REINDEX INDEX t_facts_col;
BEGIN;
CREATE OR REPLACE FUNCTION s_fn.ok_const(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RAISE EXCEPTION 'boom'; END $$;
:rollup;
:compact;
SELECT count(*) AS cells FROM pg_temp.derived('t_facts_col');
ROLLBACK;
REINDEX INDEX t_facts_col;
BEGIN;
CREATE OR REPLACE FUNCTION s_fn.ok_const(int) RETURNS int LANGUAGE sql IMMUTABLE AS $$ SELECT ('bad' || $1)::int $$;
:rollup;
:compact;
SELECT count(*) AS cells FROM pg_temp.derived('t_facts_col');
ROLLBACK;
ALTER INDEX t_facts_col SET (list_lookup = :'schema_lookup');
REINDEX INDEX t_facts_col;
DROP SCHEMA s_fn CASCADE;
:rollup;
SET sift.enable_agg = off;
:rollup;
RESET sift.enable_agg;
RESET sift.agg_force;
:compact;
SELECT count(*) AS cells FROM pg_temp.derived('t_facts_col');
ALTER INDEX t_facts_col SET (list_lookup = :'lookup');
REINDEX INDEX t_facts_col;
DROP EXTENSION pg_sift_test;
CREATE INDEX t_facts_mapped ON t_facts USING sift_col (id, entity_id, event_date, doc)
  WITH (paths = :'paths', list_lookup = :'lookup') WHERE id = 2;
CREATE INDEX t_facts_unmapped ON t_facts USING sift_col (id, entity_id, event_date, doc)
  WITH (paths = :'paths', list_lookup = :'lookup') WHERE id = 3;
CREATE INDEX t_facts_empty_list ON t_facts USING sift_col (id, entity_id, event_date, doc)
  WITH (paths = :'paths', list_lookup = :'lookup') WHERE id = 4;
SELECT name, (SELECT count(*) FROM sift.check(name::regclass)) AS problems
FROM (VALUES ('t_facts_mapped'), ('t_facts_unmapped'), ('t_facts_empty_list')) AS tests(name)
ORDER BY name;


BEGIN;
UPDATE t_lmap SET mapped_sub = 'c' WHERE id = 1;
SELECT bool_and(current) AS current FROM pg_temp.derived('t_facts_col');
COMMIT;
SELECT bool_and(current) AS current FROM pg_temp.derived('t_facts_col');
REINDEX INDEX t_facts_col;
SELECT bool_and(current) AS current FROM pg_temp.derived('t_facts_col');
BEGIN;
INSERT INTO t_lmap VALUES (5, 'a', 'x', 'a', 'duplicate', 'a', '{}');
SELECT bool_and(current) AS current FROM pg_temp.derived('t_facts_col');
COMMIT;
SELECT bool_and(current) AS current FROM pg_temp.derived('t_facts_col');
REINDEX INDEX t_facts_col;
SELECT count(*) AS problems FROM sift.check('t_facts_col');
SELECT count(*) AS cells FROM pg_temp.derived('t_facts_col');
DELETE FROM t_lmap WHERE id = 5;
DROP INDEX t_lmap_key;
REINDEX INDEX t_facts_col;
SELECT bool_and(current) AS current FROM pg_temp.derived('t_facts_col');
BEGIN;
DELETE FROM t_entities WHERE entity_id = 1;
SELECT bool_and(current) AS current FROM pg_temp.derived('t_facts_col');
COMMIT;
SELECT bool_and(current) AS current FROM pg_temp.derived('t_facts_col');
REINDEX INDEX t_facts_col;
SELECT bool_and(current) AS current FROM pg_temp.derived('t_facts_col');
SELECT count(*) AS problems FROM sift.check('t_facts_col');

DROP INDEX t_facts_mapped, t_facts_unmapped, t_facts_empty_list;
ALTER INDEX t_facts_col SET (list_lookup = 'doc.items: entity_id -> t_entities(entity_id, etype) | t_lmap(etype, cat=cat) -> (mapped_cat)');
ALTER TABLE t_lmap DROP COLUMN scope_ids;
ALTER INDEX t_facts_col RESET (list_lookup);
ALTER TABLE t_lmap DROP COLUMN mapped_sub;
ALTER TABLE t_lmap ALTER COLUMN mapped_cat TYPE varchar;
ALTER TABLE t_entities DROP CONSTRAINT t_entities_pkey;

DROP TABLE t_facts, t_lmap, t_entities;
