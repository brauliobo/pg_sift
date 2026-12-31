-- A trigram filter finds the same rows however the index was built: from rows in one run, or from runs that are merged, as for a unique index and one with several partitions.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE notes (id int NOT NULL, body text) WITH (autovacuum_enabled = false);
-- 60,000 rows exceed 1MB maintenance_work_mem so key_order = 'id' splits into multiple partitions and merges staged runs.
INSERT INTO notes SELECT i, CASE WHEN i % 11 > 0 THEN 'Row_' || i || CASE WHEN i % 20000 = 7 THEN ' Needle' ELSE '' END END FROM generate_series(1, 60000) i ORDER BY hashint4(i);
VACUUM (FREEZE, ANALYZE) notes;

CREATE FUNCTION found(condition text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	EXECUTE 'SELECT count(*) FROM notes WHERE ' || condition INTO n;
	RETURN n;
END $$;
CREATE TABLE conditions (condition text);
INSERT INTO conditions VALUES
	($q$body LIKE '%Needle%'$q$),
	($q$body ILIKE '%nEEDLE%'$q$),
	($q$body LIKE 'Row_1234%'$q$),
	($q$body LIKE '%_54321'$q$),
	($q$body = 'Row_54321'$q$),
	($q$body LIKE '%zebra%'$q$);
CREATE FUNCTION is_pruned() RETURNS bool LANGUAGE plpgsql AS $$
DECLARE line text; pruned bool := false;
BEGIN
	FOR line IN EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) SELECT count(*) FROM notes WHERE body LIKE '%zebra%' LOOP
		pruned := pruned OR line ~ '[1-9][0-9]* pruned by bloom filter';
	END LOOP;
	RETURN pruned;
END $$;

SELECT 'heap' AS build, condition, found(condition) FROM conditions;
SET sift.agg_force = on;
SET enable_seqscan = off;
CREATE INDEX notes_idx ON notes USING sift_col (id, body) WITH (skip_index = 'body: trigram');
SELECT 'one run' AS build, condition, found(condition), is_pruned() FROM conditions;
DROP INDEX notes_idx;
CREATE UNIQUE INDEX notes_idx ON notes USING sift_col (id, body) WITH (skip_index = 'body: trigram');
SELECT 'unique' AS build, condition, found(condition), is_pruned() FROM conditions;
DROP INDEX notes_idx;
SET maintenance_work_mem = '1MB';
CREATE INDEX notes_idx ON notes USING sift_col (id, body) WITH (key_order = 'id', skip_index = 'body: trigram');
SELECT count(*) > 1 AS has_partitions FROM sift.parts('notes_idx');
SELECT 'partitions' AS build, condition, found(condition), is_pruned() FROM conditions;
DROP INDEX notes_idx;

DROP TABLE conditions;
DROP FUNCTION found(text);
DROP FUNCTION is_pruned();
DROP TABLE notes;
