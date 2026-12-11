-- An UPDATE of a row a column delta moved finds its old address in the remaps of the chain. Records of another open transaction in the chain (its reads flushed them) must not make
-- every such lookup build them again: one build per change of the chain, kept while the open writer's verdict holds, and built once more when it commits. The rows are those of a heap twin.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION dblink;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\pset format unaligned
\pset tuples_only on

CREATE TABLE remapped (id int, k int, v int, pad text);
CREATE TABLE remapped_heap (LIKE remapped);
INSERT INTO remapped SELECT i, i % 50, i, repeat('x', 32) FROM generate_series(1, 4000) i;
INSERT INTO remapped_heap SELECT * FROM remapped;
CREATE INDEX remapped_idx ON remapped USING sift_col (id, k) INCLUDE (v, pad) WITH (key_order = 'id', track_changes = 'id');
UPDATE remapped SET v = v + 1 WHERE id <= 400;
UPDATE remapped_heap SET v = v + 1 WHERE id <= 400;

SELECT dblink_connect('held', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('held', 'BEGIN');
SELECT dblink_exec('held', 'SET enable_seqscan = off');
SELECT dblink_exec('held', 'UPDATE remapped SET v = v + 1 WHERE id BETWEEN 3001 AND 3010');
SELECT n FROM dblink('held', 'SELECT count(*) FROM remapped WHERE k >= 0') AS t(n bigint);
SELECT dblink_exec('held', 'UPDATE remapped SET v = v + 1 WHERE id BETWEEN 3001 AND 3010');
SELECT n FROM dblink('held', 'SELECT count(*) FROM remapped WHERE k >= 0') AS t(n bigint);
UPDATE remapped_heap SET v = v + 2 WHERE id BETWEEN 3001 AND 3010;

BEGIN;
SELECT sift._test_col_delta_remap_builds() IS NOT NULL;
UPDATE remapped SET v = v + 1 WHERE id <= 400;
UPDATE remapped_heap SET v = v + 1 WHERE id <= 400;
SELECT 'every moved row misses the TID index, the chain is built once' AS check, c[1] >= 400 AND c[2] = 1 AS ok FROM sift._test_col_delta_remap_builds() c;
SELECT dblink_exec('held', 'COMMIT');
UPDATE remapped SET v = v + 1 WHERE id BETWEEN 3001 AND 3010;
UPDATE remapped_heap SET v = v + 1 WHERE id BETWEEN 3001 AND 3010;
SELECT 'the commit of the open writer builds them once more' AS check, c[1] >= 10 AND c[2] = 1 AS ok FROM sift._test_col_delta_remap_builds() c;
COMMIT;
SELECT dblink_disconnect('held');

SET enable_seqscan = off;
BEGIN;
UPDATE remapped SET v = v + 1 WHERE id BETWEEN 401 AND 420;
UPDATE remapped_heap SET v = v + 1 WHERE id BETWEEN 401 AND 420;
SAVEPOINT undo;
UPDATE remapped SET v = -1 WHERE id BETWEEN 401 AND 420;
SELECT count(*) FROM remapped WHERE k >= 0;
UPDATE remapped SET v = -2 WHERE id BETWEEN 401 AND 420;
ROLLBACK TO undo;
UPDATE remapped SET v = v + 1 WHERE id BETWEEN 401 AND 420;
UPDATE remapped_heap SET v = v + 1 WHERE id BETWEEN 401 AND 420;
SELECT 'a rolled back savepoint drops the remaps it built' AS check, count(*) = 0 AS ok FROM remapped r JOIN remapped_heap h USING (id) WHERE id BETWEEN 401 AND 420 AND r.v <> h.v;
COMMIT;
RESET enable_seqscan;

SELECT 'every update stayed a column delta' AS check, live_rows = 4000 AND dirty_rows = 0 AND dead_rows = 0 AS ok FROM sift.status('remapped_idx');
SET enable_seqscan = off;
WITH p AS MATERIALIZED (SELECT * FROM remapped WHERE k >= 0),
     h AS MATERIALIZED (SELECT * FROM remapped_heap WHERE k >= 0)
SELECT 'the rows are those of the twin' AS check, count(*) = 0 AS ok FROM ((TABLE p EXCEPT ALL TABLE h) UNION ALL (TABLE h EXCEPT ALL TABLE p)) d;
RESET enable_seqscan;

DROP TABLE remapped, remapped_heap;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
