CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION IF NOT EXISTS dblink;
SELECT sift._test_shm_reserve(2, 1000) AS reserved;
CREATE TEMP TABLE base AS SELECT sift._test_shm_pool_used(2) AS used;

SELECT dblink_connect('b', format('dbname=%s user=%s', current_database(), current_user));
CREATE TEMP TABLE b AS SELECT pid FROM dblink('b', 'SELECT pg_backend_pid()') AS t(pid int);
SELECT dblink_exec('b', 'BEGIN');
SELECT released FROM dblink('b', 'SELECT sift._test_shm_release(2, 1000)::text') AS t(released text);
SELECT sift._test_shm_pool_used(2) = (SELECT used FROM base) AS held_in_xact;
SELECT dblink_exec('b', 'COMMIT');
SELECT (SELECT used FROM base) - sift._test_shm_pool_used(2) AS returned_while_connected;
SELECT pg_terminate_backend(pid, 10000) AS exited FROM b;
SELECT dblink_disconnect('b');

DROP TABLE b, base;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
