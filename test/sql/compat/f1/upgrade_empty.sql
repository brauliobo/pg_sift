-- sift.upgrade_table() of a Format 1 sift_table that holds no block, made empty or truncated: Format 1 writes its first block with its first row, so the table is Format 1 until
-- the upgrade rewrites it, and its new rows go to Format 2.0 after it; a Format 2.0 table is left as it is.
SET client_min_messages = warning;
SET sift.test_create_format1 = on;
CREATE TABLE ue (id int, v text) USING sift_table;
CREATE TABLE ut (id int, v text) USING sift_table;
INSERT INTO ut SELECT i, 'x' FROM generate_series(1, 100) i;
TRUNCATE ut;
SET sift.test_create_format1 = off;
CREATE TABLE u2 (id int, v text) USING sift_table;
SELECT r::text, f.major AS format FROM unnest(ARRAY['ue', 'ut', 'u2']::regclass[]) r, LATERAL sift.index_format(r) f;
SELECT sift.upgrade_table('ue') AS ue, sift.upgrade_table('ut') AS ut, sift.upgrade_table('u2') AS u2;
SELECT r::text, f.major AS format FROM unnest(ARRAY['ue', 'ut', 'u2']::regclass[]) r, LATERAL sift.index_format(r) f;
INSERT INTO ue VALUES (1, 'a');
INSERT INTO ut VALUES (2, 'b');
SELECT r::text, f.major AS format FROM unnest(ARRAY['ue', 'ut']::regclass[]) r, LATERAL sift.index_format(r) f;
SELECT * FROM ue UNION ALL SELECT * FROM ut ORDER BY 1;
SELECT sift.upgrade_table('ue') AS again;
DROP TABLE ue, ut, u2;
