-- Fetches by address of rows whose column deltas the transaction still stages: a TID scan reads a row of a granule, the transaction updates another row of it in place, and a fetch of that
-- row by its address reads its new value, not the patches it read before, nor those of a savepoint rolled back. An empty TEMP sift_table (new, or truncated) answers a fetch by address with no row.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET enable_seqscan = off;
CREATE TABLE fpd (id int PRIMARY KEY, counter_a int, label text) USING sift_table WITH (autovacuum_enabled = off);
INSERT INTO fpd SELECT g, g, 'l' || g FROM generate_series(1, 8) g;
BEGIN;
SELECT id, counter_a FROM fpd WHERE ctid = (SELECT ctid FROM fpd WHERE id = 1);
UPDATE fpd SET counter_a = 100 WHERE id = 2;
SELECT id, counter_a FROM fpd WHERE ctid = (SELECT ctid FROM fpd WHERE id = 2);
UPDATE fpd SET counter_a = 200 WHERE id = 2;
SELECT id, counter_a FROM fpd WHERE ctid = (SELECT ctid FROM fpd WHERE id = 2);
SAVEPOINT s;
UPDATE fpd SET counter_a = 300 WHERE id IN (2, 3);
ROLLBACK TO s;
SELECT id, counter_a FROM fpd WHERE ctid IN (SELECT ctid FROM fpd WHERE id IN (2, 3)) ORDER BY id;
COMMIT;
DROP TABLE fpd;
-- empty temporary tables
CREATE TEMP TABLE fpd_tmp (id int, label text) USING sift_table;
SELECT * FROM fpd_tmp WHERE ctid = '(0,1)';
SELECT * FROM fpd_tmp WHERE ctid > '(0,1)';
TRUNCATE fpd_tmp;
SELECT * FROM fpd_tmp WHERE ctid = '(0,1)';
UPDATE fpd_tmp SET label = 'x' WHERE ctid = '(0,1)';
INSERT INTO fpd_tmp VALUES (1, 'a');
SELECT id, label FROM fpd_tmp WHERE ctid = (SELECT ctid FROM fpd_tmp LIMIT 1);
DROP TABLE fpd_tmp;
