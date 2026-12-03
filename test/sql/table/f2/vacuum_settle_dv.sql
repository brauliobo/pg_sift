-- VACUUM settles the deletion vectors of the parts whose deletes every snapshot sees, through the one settle of sift_col and sift_table (col/f2/del/delvec.c): the settled vector replaces
-- the old one, whose blocks go back to the free space map, and the rows that a later INSERT writes into them read back with the rows that stayed (R2-B4-03). A vector whose deleters all
-- rolled back is dropped (a prepared transaction keeps its deletes in the vector until it rolls back), and a read before the VACUUM does not keep the vector it pinned: the settle moves
-- the generation of the vector. The release of every extent of a vector larger than one extent is test/unit/col/f2/del/delvec_big.c.
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;

CREATE TABLE sdv (id int, v int) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE sdv_h (id int, v int);
CREATE VIEW sdv_dv AS SELECT sum(p.ndead) AS dead, bool_or(p.has_dv) AS has_dv FROM sift._test_f2_partitions('sdv') t, sift._test_f2_parts('sdv', t.part_id, t.key_lo) p;
CREATE VIEW sdv_diff AS SELECT (SELECT count(*) FROM (TABLE sdv EXCEPT ALL TABLE sdv_h) x) AS sift_only, (SELECT count(*) FROM (TABLE sdv_h EXCEPT ALL TABLE sdv) x) AS heap_only;
INSERT INTO sdv SELECT g, g FROM generate_series(1, 50000) g;
INSERT INTO sdv_h SELECT g, g FROM generate_series(1, 50000) g;
VACUUM (FREEZE) sdv;

-- Every deleter rolled back: the settle empties the vector and drops it
BEGIN;
DELETE FROM sdv WHERE id % 2 = 0;
SELECT count(*) FROM sdv;
PREPARE TRANSACTION 'sdv_abort';
SELECT * FROM sdv_dv;
SELECT count(*) FROM sdv;
ROLLBACK PREPARED 'sdv_abort';
VACUUM (FREEZE) sdv;
SELECT * FROM sdv_dv;
SELECT * FROM sdv_diff;

-- Committed deleters and one that rolls back in one vector: the settle keeps the rows of the committed ones dead, a read before it sees the new vector after it
DELETE FROM sdv WHERE id % 97 = 0;
DELETE FROM sdv_h WHERE id % 97 = 0;
BEGIN;
DELETE FROM sdv WHERE id % 3 = 0;
SELECT count(*) FROM sdv;
PREPARE TRANSACTION 'sdv_abort';
SELECT count(*) AS rows, sum(v::bigint) AS total FROM sdv;
SELECT * FROM sdv_dv;
ROLLBACK PREPARED 'sdv_abort';
SELECT count(*) AS rows, sum(v::bigint) AS total FROM sdv;
VACUUM (FREEZE) sdv;
SELECT * FROM sdv_dv;
SELECT count(*) AS rows, sum(v::bigint) AS total FROM sdv;
SELECT * FROM sdv_diff;

-- The blocks of the old vectors take new rows, which read back with the rows that stayed
DELETE FROM sdv WHERE id % 89 = 0;
DELETE FROM sdv_h WHERE id % 89 = 0;
VACUUM (FREEZE) sdv;
INSERT INTO sdv SELECT g, g FROM generate_series(50001, 60000) g;
INSERT INTO sdv_h SELECT g, g FROM generate_series(50001, 60000) g;
VACUUM (FREEZE) sdv;
DELETE FROM sdv WHERE id % 83 = 0;
DELETE FROM sdv_h WHERE id % 83 = 0;
SELECT count(*) AS rows, sum(v::bigint) AS total FROM sdv;
VACUUM (FREEZE) sdv;
SELECT * FROM sdv_dv;
SELECT count(*) AS rows, sum(v::bigint) AS total FROM sdv;
SELECT * FROM sdv_diff;
SELECT index, segment, problem, detail FROM sift.check('sdv');

DROP VIEW sdv_dv, sdv_diff;
DROP TABLE sdv, sdv_h;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
