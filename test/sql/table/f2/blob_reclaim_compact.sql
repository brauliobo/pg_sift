-- The wide values of a sift_table go with their rows when a compaction drops them (a DELETE, an UPDATE that writes the row again) and with their column when it is dropped: VACUUM gives their
-- pages back at once, and the values of the rows kept read back as they were.
-- requires: build col
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;

CREATE FUNCTION brc_val(i int) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT string_agg(md5((i * 10000 + j)::text), '') FROM generate_series(1, 2048) j $$;
CREATE TABLE brc (id int, v text, w text) USING sift_table;
INSERT INTO brc SELECT i, brc_val(i), brc_val(-i) FROM generate_series(1, 120) i;
VACUUM brc;
SELECT used_blocks AS full_blocks FROM sift.space('brc') \gset

DELETE FROM brc WHERE id % 2 = 0;
VACUUM brc;
SELECT used_blocks < :full_blocks * 0.6 AS delete_reclaimed FROM sift.space('brc');
SELECT used_blocks AS half_blocks FROM sift.space('brc') \gset

UPDATE brc SET id = id + 1000 WHERE id % 4 = 1;
VACUUM brc;
SELECT used_blocks < :half_blocks * 1.2 AS update_reclaimed FROM sift.space('brc');
SELECT used_blocks AS upd_blocks FROM sift.space('brc') \gset

-- the next compaction rewrites the part without the dropped column: the values of w go for the rows it keeps, both values for those it drops
ALTER TABLE brc DROP COLUMN w;
DELETE FROM brc WHERE id % 4 = 3;
VACUUM brc;
SELECT used_blocks < :upd_blocks * 0.4 AS drop_column_reclaimed FROM sift.space('brc');

SELECT count(*) AS rows, bool_and(v = brc_val(id % 1000)) AS same FROM brc;
SELECT count(*) AS findings FROM sift.check('brc', false, 100);

DROP TABLE brc;

-- a dropped row's cells of a column of elements are not read as cells of rows: the one element of row 1 sizes that column, and the compaction drops row 150
CREATE TABLE brc_el (id int, items jsonb, v text) USING sift_table;
SELECT sift.table_set_paths('brc_el', 'items', 'items[]{kind text}') IS NOT NULL AS paths_set;
INSERT INTO brc_el SELECT i, CASE WHEN i = 1 THEN '[{"kind": "a"}]' ELSE '[]' END::jsonb, CASE WHEN i % 50 = 0 THEN brc_val(i) END FROM generate_series(1, 200) i;
VACUUM brc_el;
DELETE FROM brc_el WHERE id = 150;
VACUUM brc_el;
SELECT count(*) AS rows, count(*) FILTER (WHERE jsonb_array_length(items) = 1) AS with_element, bool_and(v IS NULL OR v = brc_val(id)) AS same FROM brc_el;
SELECT count(*) AS findings FROM sift.check('brc_el', false, 100);
DROP TABLE brc_el;

-- a spill of > 8192 rows with only one element in row 1 must not read the element column's tag array by row index past its 8 KB AllocSet block
CREATE TABLE brc_el_spill (id int, items jsonb, v text) USING sift_table;
SELECT sift.table_set_paths('brc_el_spill', 'items', 'items[]{kind text}') IS NOT NULL AS paths_set;
INSERT INTO brc_el_spill SELECT i, CASE WHEN i = 1 THEN '[{"kind": "a"}]' ELSE '[]' END::jsonb, CASE WHEN i = 50 THEN brc_val(i) END FROM generate_series(1, 10000) i;
SELECT count(*) AS rows, count(*) FILTER (WHERE jsonb_array_length(items) = 1) AS with_element, bool_and(v IS NULL OR v = brc_val(id)) AS same FROM brc_el_spill;
SELECT count(*) AS findings FROM sift.check('brc_el_spill', false, 100);
DROP TABLE brc_el_spill;

-- the participants of a VACUUM (PARALLEL 2) hand the leader the wide values of exactly the rows they dropped (where workers are free; the leader alone otherwise)
CREATE FUNCTION brc_small(i int) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT string_agg(md5((i * 10000 + j)::text), '') FROM generate_series(1, 256) j $$;
CREATE TABLE brc_par (id int, v text) USING sift_table;
INSERT INTO brc_par SELECT i, CASE WHEN i % 10 = 0 THEN brc_small(i) END FROM generate_series(1, 20000) i;
INSERT INTO brc_par SELECT i, CASE WHEN i % 10 = 0 THEN brc_small(i) END FROM generate_series(20001, 40000) i;
VACUUM brc_par;
SELECT used_blocks AS par_full_blocks FROM sift.space('brc_par') \gset
DELETE FROM brc_par WHERE id % 20 < 10;
SET max_parallel_maintenance_workers = 2;
VACUUM (PARALLEL 2) brc_par;
RESET max_parallel_maintenance_workers;
SELECT used_blocks < :par_full_blocks * 0.6 AS parallel_reclaimed FROM sift.space('brc_par');
SELECT count(*) AS rows, bool_and(v IS NULL OR v = brc_small(id)) AS same FROM brc_par;
SELECT count(*) AS findings FROM sift.check('brc_par', false, 100);
DROP TABLE brc_par;
DROP FUNCTION brc_small(int);
DROP FUNCTION brc_val(int);
RESET client_min_messages;
