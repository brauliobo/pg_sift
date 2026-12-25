-- A sub-threshold col_delta chain that sift_f2_fold_due() intentionally leaves
-- as a patch must not make delta_work_remains() defer tail relocation and
-- strand reusable free space across sift.maintain() passes.
\set ON_ERROR_STOP on
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

DROP TABLE IF EXISTS facts CASCADE;
CREATE TABLE facts (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    k2 int NOT NULL,
    c1 int NOT NULL,
    val text NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO facts
SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text)
FROM generate_series(1, 60000) g; -- multi-granule parts to force tail relocation during maintain

CREATE INDEX col_idx ON facts USING sift_col (k1, k2, c1, val);

UPDATE facts SET c1 = c1 + 1, val = md5((id + 100000)::text) || md5((id * 7 + 1)::text) WHERE id BETWEEN 1 AND 2000;
SELECT status = 'done' AS m1_done FROM sift.maintain('col_idx');
UPDATE facts SET c1 = c1 + 1, val = md5((id + 200000)::text) || md5((id * 7 + 2)::text) WHERE id BETWEEN 2001 AND 4000;
SELECT status = 'done' AS m2_done FROM sift.maintain('col_idx');
UPDATE facts SET c1 = c1 + 1, val = md5((id + 300000)::text) || md5((id * 7 + 3)::text) WHERE id BETWEEN 4001 AND 6000;
SELECT status = 'done' AS m3_done FROM sift.maintain('col_idx');

SELECT st.free_bytes::numeric / GREATEST(st.size_bytes, 1) <= 0.20 AS free_pct_ok,
       sp.pending_blocks = 0 AS no_pending
FROM sift.status('col_idx') st, sift.space('col_idx') sp;

SELECT count(*) = 0 AS check_ok FROM sift.check('col_idx', true);

SET enable_seqscan = off;
SET enable_bitmapscan = off;
CREATE TEMP TABLE _t_idx AS
SELECT k1, k2, c1, val FROM facts WHERE k1 >= 0;
RESET enable_seqscan;
RESET enable_bitmapscan;

SET enable_indexscan = off;
SET enable_bitmapscan = off;
SET enable_indexonlyscan = off;
CREATE TEMP TABLE _t_heap AS
SELECT k1, k2, c1, val FROM facts WHERE k1 >= 0;
RESET enable_indexscan;
RESET enable_bitmapscan;
RESET enable_indexonlyscan;

SELECT count(*) = 0 AS parity_ok FROM (
    (SELECT * FROM _t_idx EXCEPT ALL SELECT * FROM _t_heap)
    UNION ALL
    (SELECT * FROM _t_heap EXCEPT ALL SELECT * FROM _t_idx)
) d;

DROP TABLE facts CASCADE;
DROP EXTENSION pg_sift;
