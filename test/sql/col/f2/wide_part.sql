-- A sift_col index keeps wide values in the granules of its parts: a part of more than 1 GB of them is written, read and checked like any other
-- (the writer of a part never held it in one palloc), and rows of that width are cut into granules by their bytes, not only by their count.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
DO $$ BEGIN PERFORM set_config('default_toast_compression', 'lz4', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;

-- one wide value (32 MB), by an insert and by maintenance
CREATE TABLE wide1 (id int, v text);
CREATE INDEX wide1_idx ON wide1 USING sift_col (id, v);
INSERT INTO wide1 SELECT 1, repeat('a', 32 * 1024 * 1024);
SELECT id, length(v) FROM wide1;
SELECT sift.col_maintain('wide1_idx');
SELECT id, length(v), count(*) OVER () AS rows FROM wide1;
SELECT count(*) AS problems FROM sift.check('wide1_idx');
DROP TABLE wide1;

-- five 220 MB values in one part: the 1.10 GB of their granules exceed MaxAllocSize (what a StringInfo holds) and cut granules by bytes
CREATE TABLE wide11 (id int, v text);
INSERT INTO wide11 SELECT i, repeat(md5(i::text), 6875000) FROM generate_series(1, 5) i;
SET maintenance_work_mem = '2GB';
CREATE INDEX wide11_idx ON wide11 USING sift_col (id, v);
RESET maintenance_work_mem;
SELECT count(*) AS problems FROM sift.check('wide11_idx');
SELECT count(*) AS rows, sum(length(v)) AS bytes, bool_and(v = repeat(md5(id::text), 6875000)) AS same FROM wide11;
DROP TABLE wide11;
RESET default_toast_compression;

