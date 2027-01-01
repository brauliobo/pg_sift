-- sift.verify and sift.check read a sift_table with parts, changed rows and deleted rows, and report nothing
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
CREATE TABLE t (id int PRIMARY KEY, n int NOT NULL, v text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO t SELECT g, g % 10, 'v' || g FROM generate_series(1, 3000) g;
VACUUM (FREEZE) t;
UPDATE t SET n = n + 1 WHERE id % 100 = 0;
DELETE FROM t WHERE id % 97 = 0;
SELECT sift.verify('t');
SELECT count(*) AS problems FROM sift.check('t');
SELECT count(*), sum(n) FROM t;
DROP TABLE t;
