-- An ALTER TABLE of several actions that change the type of columns folds the column delta chains into the parts once, before its first action, and the fold rewrites the parts of a
-- partition in the chunks of VACUUM (a small maintenance budget: one part a chunk), each in a context of its own: every column keeps the values the updates gave it.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;

CREATE TABLE am (k int PRIMARY KEY, a int NOT NULL, b numeric(10, 2), c text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO am SELECT g, g, g / 4.0, 'c' || g FROM generate_series(1, 6000) g;
INSERT INTO am SELECT g, g, g / 4.0, 'c' || g FROM generate_series(6001, 12000) g;
INSERT INTO am SELECT g, g, g / 4.0, 'c' || g FROM generate_series(12001, 18000) g;
VACUUM (FREEZE) am;
UPDATE am SET a = -a WHERE k % 97 = 0;
UPDATE am SET b = b + 0.25, c = c || '!' WHERE k % 101 = 0;
SELECT count(*) FILTER (WHERE a < 0) AS negated, sum(b) AS b_sum, count(*) FILTER (WHERE c LIKE '%!') AS marked FROM am;

SET maintenance_work_mem = '1MB';
ALTER TABLE am ALTER COLUMN a TYPE bigint, ALTER COLUMN b TYPE numeric, ADD COLUMN z int DEFAULT 7, ALTER COLUMN c TYPE varchar(20);
RESET maintenance_work_mem;
SELECT count(*) FILTER (WHERE a < 0) AS negated, sum(b) AS b_sum, count(*) FILTER (WHERE c LIKE '%!') AS marked, sum(z) AS z_sum FROM am;
SELECT k, a, b, c, z FROM am WHERE k IN (97, 101, 9797, 10100) ORDER BY k;
SELECT pg_typeof(a), pg_typeof(b), pg_typeof(c) FROM am LIMIT 1;

-- the updates after the change of type are column deltas of the new kinds
UPDATE am SET a = a * 2, b = b * 2 WHERE k IN (97, 101);
SELECT k, a, b FROM am WHERE k IN (97, 101) ORDER BY k;
SELECT count(*) AS problems FROM sift.check('am'::regclass, true);
DROP TABLE am;
