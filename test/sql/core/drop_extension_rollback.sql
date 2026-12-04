-- A DROP EXTENSION that the transaction (or the savepoint) rolls back still leaves the stage of the rows the transaction wrote, its memory and its shared locks to the callbacks
-- of the end of the transaction, whatever the catalog cache says of the library by then (a statement after the DROP looked and found no access method of it): the next statements
-- write into the table that came back, and the rows are those of the statements that committed.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
\set VERBOSITY terse
CREATE TABLE de (id int PRIMARY KEY, v int) USING sift_table;
INSERT INTO de SELECT g, g FROM generate_series(1, 1000) g;

BEGIN;
INSERT INTO de VALUES (1001, 1001);
SAVEPOINT s;
INSERT INTO de VALUES (1002, 1002);
DROP EXTENSION pg_sift CASCADE;
SELECT count(*) AS access_methods FROM pg_am WHERE amname LIKE 'sift%';
ROLLBACK TO s;
INSERT INTO de VALUES (1003, 1003);
COMMIT;
SELECT count(*) AS rows, sum(id) AS ids FROM de;

BEGIN;
INSERT INTO de VALUES (1004, 1004);
DROP EXTENSION pg_sift CASCADE;
SELECT count(*) AS access_methods FROM pg_am WHERE amname LIKE 'sift%';
ROLLBACK;
INSERT INTO de VALUES (1005, 1005);
UPDATE de SET v = -v WHERE id = 1005;
SELECT count(*) AS rows, sum(id) AS ids, min(v) AS min_v FROM de;
SELECT count(*) AS problems FROM sift.check('de');

DROP TABLE de;
DROP EXTENSION pg_sift;
