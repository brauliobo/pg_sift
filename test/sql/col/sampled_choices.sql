-- The choices that CREATE INDEX makes from a sample of the table count values of every storage: by value, of a fixed length, short, compressed, NULL and
-- missing in the stored row. A value counts the same however it is stored, so each table below gets the choice of its plain copy.
SET sift.test_create_format1 = on;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE FUNCTION option_of(index_name text, option text) RETURNS text LANGUAGE sql AS
$$ SELECT coalesce((SELECT o FROM pg_class c, unnest(c.reloptions) o WHERE c.relname = index_name AND o LIKE option || '=%'), 'not set') $$;

-- few: 5 uuids, 7 long texts that compress, 3 dates with NULLs; many: one value a row
CREATE TABLE kinds (id int, code uuid, note text, day date, many text) WITH (autovacuum_enabled = off);
INSERT INTO kinds SELECT i, md5((i % 5)::text)::uuid, repeat('n' || i % 7, 2000), CASE WHEN i % 4 > 0 THEN date '2020-01-01' + i % 4 END, md5(i::text)
FROM generate_series(1, 30000) i;
VACUUM (FREEZE, ANALYZE) kinds;
CREATE INDEX kinds_col ON kinds USING sift_col (id, code, note, day, many) WITH (rollup_columns = 'auto');
SELECT option_of('kinds_col', 'rollup_columns');
SELECT sift.col_verify('kinds_col', true);

-- a column added later has its default in no stored row
CREATE TABLE added (id int, a int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO added SELECT i, i % 5, repeat('x', 100) FROM generate_series(1, 30000) i;
ALTER TABLE added ADD COLUMN b text DEFAULT 'same';
VACUUM (FREEZE, ANALYZE) added;
CREATE INDEX added_col ON added USING sift_col (id, a, b) WITH (rollup_columns = 'auto');
SELECT option_of('added_col', 'rollup_columns');
SELECT sift.col_verify('added_col', true);

-- deleted rows and rows of an aborted insert are not sampled: they would make "a" a column of many values
CREATE TABLE holes (id int, a int, b int, pad text) WITH (autovacuum_enabled = off);
-- 60k inserted so 30k live rows remain after the half-table DELETE above the sampling threshold
INSERT INTO holes SELECT i, CASE WHEN i % 2 = 0 THEN i % 5 ELSE i END, i % 7, repeat('x', 100) FROM generate_series(1, 60000) i;
DELETE FROM holes WHERE id % 2 = 1;
BEGIN;
INSERT INTO holes SELECT i, i, i, repeat('x', 100) FROM generate_series(1, 30000) i;
ROLLBACK;
ANALYZE holes;
CREATE INDEX holes_col ON holes USING sift_col (id, a, b) WITH (rollup_columns = 'auto');
SELECT option_of('holes_col', 'rollup_columns');

-- arrays: NULL, empty, with NULL elements, and so long that they are compressed
CREATE TABLE lists (id int, sparse text[], long text[]) WITH (autovacuum_enabled = off);
INSERT INTO lists SELECT i, CASE i % 4 WHEN 0 THEN NULL WHEN 1 THEN '{}' WHEN 2 THEN ARRAY[NULL, 'a' || i] ELSE ARRAY['a' || i, 'b' || i % 50, NULL] END,
	array_fill('r' || i % 5, ARRAY[1500]) FROM generate_series(1, 12000) i;
VACUUM (FREEZE, ANALYZE) lists;
CREATE INDEX lists_col ON lists USING sift_col (id, sparse, long);
SELECT option_of('lists_col', 'paths');
SELECT leaf, path, type FROM sift.col_leaves('lists_col') ORDER BY leaf;
SELECT sift.col_verify('lists_col', true);

DROP TABLE kinds, added, holes, lists;
DROP FUNCTION option_of;
