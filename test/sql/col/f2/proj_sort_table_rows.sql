-- A sort projection of a sift_table answers ORDER BY .. LIMIT through Sift Projection Scan by the row addresses of the table, which no heap visibility map covers: the scan is never an
-- index-only one there and reads each row from the table, while the same projection of a sift_col index over a heap reads the index alone where the map lets it.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE st (k int, v int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO st SELECT g, g * 10 FROM generate_series(1, 5000) g;
SELECT sift.create_projection('st', 'st_by_k', 'ORDER BY k');
ANALYZE st;
CREATE TABLE sh (k int, v int) WITH (autovacuum_enabled = false);
INSERT INTO sh SELECT g, g * 10 FROM generate_series(1, 5000) g;
CREATE INDEX sh_col ON sh USING sift_col (k, v);
SELECT sift.create_projection('sh_col', 'sh_by_k', 'ORDER BY k');
VACUUM ANALYZE sh;
RESET client_min_messages;
EXPLAIN (VERBOSE, COSTS OFF) SELECT k, v FROM st ORDER BY k LIMIT 5;
SELECT k, v FROM st ORDER BY k LIMIT 5;
DELETE FROM st WHERE k IN (2, 4);
SELECT k, v FROM st ORDER BY k LIMIT 5;
EXPLAIN (VERBOSE, COSTS OFF) SELECT k, v FROM sh ORDER BY k LIMIT 5;
SELECT k, v FROM sh ORDER BY k LIMIT 5;
DROP TABLE st, sh;
