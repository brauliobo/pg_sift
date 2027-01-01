-- An error raised inside a statement hook fails that statement once: the session goes on, and nothing the hook held stays held.
SET client_min_messages = warning;
SELECT pg_backend_pid() AS pid \gset
-- a table without sift: its statements pass the hooks
CREATE TABLE hook_plain (id int PRIMARY KEY, v int);
INSERT INTO hook_plain SELECT g, g FROM generate_series(1, 100) g;
UPDATE hook_plain SET v = v + 1 WHERE id = 7;
DELETE FROM hook_plain WHERE id = 8;
PREPARE hook_lookup AS SELECT v FROM hook_plain WHERE id = 7;
EXECUTE hook_lookup;
CREATE TABLE hook_docs (id int, body text) WITH (autovacuum_enabled = false);
CREATE INDEX hook_docs_body ON hook_docs USING sift (body);
INSERT INTO hook_docs VALUES (0, 'first');
\set VERBOSITY sqlstate
-- the flush of the staged rows, after the executor ran
SET sift.test_callback_fault = 'bm25_wbuf_fill_stage_cb';
INSERT INTO hook_docs SELECT g, 'delta ' || g FROM generate_series(1, 300) g;
RESET sift.test_callback_fault;
SELECT count(*) FROM hook_docs WHERE body @@> 'delta';
-- a cancel with rows staged: the abort drops them, and no later statement writes them
SET statement_timeout = '1s';
INSERT INTO hook_docs SELECT g, 'echo ' || g || CASE WHEN g = 200 THEN pg_sleep(30)::text ELSE '' END FROM generate_series(1, 300) g;
RESET statement_timeout;
SELECT count(*) FROM hook_docs WHERE body @@> 'echo';
INSERT INTO hook_docs SELECT g, 'delta ' || g FROM generate_series(1, 300) g;
UPDATE hook_docs SET body = 'golf ' || id WHERE id <= 10;
DELETE FROM hook_docs WHERE id > 200;
SELECT count(*) FILTER (WHERE body @@> 'delta') AS delta, count(*) FILTER (WHERE body @@> 'golf') AS golf FROM hook_docs;
-- the object access hook
BEGIN;
SET LOCAL sift.test_callback_fault = 'object_access';
DROP INDEX hook_docs_body;
ROLLBACK;
SELECT count(*) FROM hook_docs WHERE body @@> 'golf';
-- the hook of the statements that drop, copy or move a database
SET sift.test_callback_fault = 'sift_rs_maint_drain_utility_cb';
DROP DATABASE IF EXISTS hook_no_such_database;
RESET sift.test_callback_fault;
DROP DATABASE IF EXISTS hook_no_such_database;
SELECT pg_backend_pid() = :pid AS same_backend, count(*) AS locks_held FROM pg_locks WHERE relation IN ('hook_docs'::regclass, 'hook_docs_body'::regclass) AND pid = pg_backend_pid() AND mode <> 'AccessShareLock';
DROP TABLE hook_plain, hook_docs;
