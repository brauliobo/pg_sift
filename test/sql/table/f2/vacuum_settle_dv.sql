-- VACUUM settles the deletion vectors of the parts whose deletes every snapshot sees, through the one settle of sift_col and sift_table (col/f2/del/delvec.c): the settled vector replaces
-- the old one, whose blocks go back to the free space map, and the rows that a later INSERT writes into them read back with the rows that stayed (R2-B4-03).
SET sift.test_create_format1 = off;
SET client_min_messages = warning;

CREATE TABLE sdv (id int, v int) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE sdv_h (id int, v int);
INSERT INTO sdv SELECT g, g FROM generate_series(1, 50000) g;
INSERT INTO sdv_h SELECT g, g FROM generate_series(1, 50000) g;
VACUUM (FREEZE) sdv;
DELETE FROM sdv WHERE id % 97 = 0;
DELETE FROM sdv WHERE id % 89 = 0;
DELETE FROM sdv_h WHERE id % 97 = 0 OR id % 89 = 0;
VACUUM (FREEZE) sdv;
INSERT INTO sdv SELECT g, g FROM generate_series(50001, 60000) g;
INSERT INTO sdv_h SELECT g, g FROM generate_series(50001, 60000) g;
VACUUM (FREEZE) sdv;
DELETE FROM sdv WHERE id % 83 = 0;
DELETE FROM sdv_h WHERE id % 83 = 0;
VACUUM (FREEZE) sdv;
SELECT count(*) AS rows, sum(v::bigint) AS total FROM sdv;
SELECT (SELECT count(*) FROM (TABLE sdv EXCEPT ALL TABLE sdv_h) x) AS sift_only, (SELECT count(*) FROM (TABLE sdv_h EXCEPT ALL TABLE sdv) x) AS heap_only;
SELECT index, segment, problem, detail FROM sift.check('sdv');

DROP TABLE sdv, sdv_h;
