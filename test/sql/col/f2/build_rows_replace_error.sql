-- An index build that fails while it replaces its row buffer ends with an ERROR, in the backend and in a parallel worker
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
\set VERBOSITY terse
CREATE TABLE t (id int, score int) WITH (autovacuum_enabled = off);
-- Enough rows that a build fills its first row buffer and has to replace it
INSERT INTO t SELECT g, g % 101 FROM generate_series(1, 100000) g;
CREATE INDEX t_base ON t USING sift_col (id, score);

SET sift.test_dsm_fail = 'proj_rows_renew';
CREATE INDEX t_proj ON t USING sift_proj (score, id);
RESET sift.test_dsm_fail;
CREATE INDEX t_proj ON t USING sift_proj (score, id);
SELECT count(*) FROM sift.check('t_proj');
DROP INDEX t_proj, t_base;

SET max_parallel_maintenance_workers = 2;
SET min_parallel_table_scan_size = 0;
SET parallel_leader_participation = off;
SET maintenance_work_mem = '256MB';
SET sift.test_dsm_fail = 'build_rows_renew';
CREATE INDEX t_par ON t USING sift_col (id, score);
RESET sift.test_dsm_fail;
CREATE INDEX t_par ON t USING sift_col (id, score);
SELECT sift.col_verify('t_par');
DROP TABLE t;
DROP EXTENSION pg_sift;
