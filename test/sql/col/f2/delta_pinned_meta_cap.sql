-- Repeated UPDATEs on a sift_col index under a pinned REPEATABLE READ snapshot must keep
-- meta_bytes bounded relative to data_bytes (capping col_delta and spilling excess updates
-- to L0 without exhausting metadata slabs), and post-release sift.maintain() must fold and
-- relocate the tail so free space converges cleanly.
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION dblink;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE facts (
  id int PRIMARY KEY,
  k1 int NOT NULL,
  k2 int NOT NULL,
  c1 int NOT NULL,
  val text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text)
FROM generate_series(1, 50000) g;

CREATE INDEX col_idx ON facts USING sift_col (k1, k2, c1, val);

SELECT dblink_connect('pin_reader', format(
  'dbname=%s port=%s host=%s user=%s',
  current_database(),
  current_setting('port'),
  split_part(current_setting('unix_socket_directories'), ',', 1),
  current_user
)) \g /dev/null
SELECT dblink_exec('pin_reader', 'BEGIN ISOLATION LEVEL REPEATABLE READ') \g /dev/null
SELECT v FROM dblink('pin_reader', 'SELECT 1') AS t(v int) \g /dev/null

UPDATE facts SET c1 = c1 + 1, val = md5((id + 100000)::text) || md5((id * 7 + 1)::text) WHERE id BETWEEN 1 AND 2500;
UPDATE facts SET c1 = c1 + 1, val = md5((id + 200000)::text) || md5((id * 7 + 2)::text) WHERE id BETWEEN 2501 AND 5000;
UPDATE facts SET c1 = c1 + 1, val = md5((id + 300000)::text) || md5((id * 7 + 3)::text) WHERE id BETWEEN 5001 AND 7500;
UPDATE facts SET c1 = c1 + 1, val = md5((id + 400000)::text) || md5((id * 7 + 4)::text) WHERE id BETWEEN 7501 AND 10000;
UPDATE facts SET c1 = c1 + 1, val = md5((id + 500000)::text) || md5((id * 7 + 5)::text) WHERE id BETWEEN 10001 AND 12500;
UPDATE facts SET c1 = c1 + 1, val = md5((id + 600000)::text) || md5((id * 7 + 6)::text) WHERE id BETWEEN 12501 AND 15000;
UPDATE facts SET c1 = c1 + 1, val = md5((id + 700000)::text) || md5((id * 7 + 7)::text) WHERE id BETWEEN 15001 AND 17500;
UPDATE facts SET c1 = c1 + 1, val = md5((id + 800000)::text) || md5((id * 7 + 8)::text) WHERE id BETWEEN 17501 AND 20000;

SELECT meta_bytes::numeric / NULLIF(data_bytes, 0) <= 0.50 AS pinned_meta_ok
FROM sift.status('col_idx'::regclass);

SELECT dblink_exec('pin_reader', 'COMMIT') \g /dev/null
SELECT dblink_disconnect('pin_reader') \g /dev/null

SELECT status FROM sift.maintain('col_idx');

SELECT free_bytes::numeric / NULLIF(size_bytes, 0) <= 0.20 AS post_maintain_free_ok
FROM sift.status('col_idx'::regclass);

SELECT count(*) AS check_problems FROM sift.check('col_idx'::regclass, true);

BEGIN;
SET LOCAL enable_seqscan = off;
SET LOCAL enable_bitmapscan = off;
CREATE TEMP TABLE t_idx AS SELECT k1, k2, c1, val FROM facts WHERE k1 >= 0;
COMMIT;

BEGIN;
SET LOCAL enable_seqscan = on;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = off;
SET LOCAL enable_indexonlyscan = off;
CREATE TEMP TABLE t_heap AS SELECT k1, k2, c1, val FROM facts WHERE k1 >= 0;
COMMIT;

SELECT (SELECT count(*) FROM (SELECT * FROM t_idx EXCEPT ALL SELECT * FROM t_heap) a) +
       (SELECT count(*) FROM (SELECT * FROM t_heap EXCEPT ALL SELECT * FROM t_idx) b) AS parity_diffs;

DROP TABLE t_idx, t_heap, facts;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift;
