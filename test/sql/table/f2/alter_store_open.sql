-- An ALTER TABLE that leaves a sift_table whose store cannot open (here ADD COLUMN past the 1,600 leaves a store keeps, counting the leaves of the declared paths) is refused by the ALTER
-- itself: the table stays readable, and DROP COLUMN and VACUUM FULL still work, instead of every later statement failing to open it.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
DO $$ BEGIN EXECUTE (SELECT format('CREATE TABLE aso (doc jsonb, %s) USING sift_table', string_agg(format('c%s int', g), ', ')) FROM generate_series(1, 1595) g); END $$;
SELECT sift.table_set_paths('aso', 'doc', 'doc->a int, doc->b int, doc->c int, doc->d int') IS NULL AS declared;
INSERT INTO aso (doc, c1) SELECT jsonb_build_object('a', g), g FROM generate_series(1, 3) g;
ALTER TABLE aso ADD COLUMN extra int;
SELECT c1, doc->>'a' AS a FROM aso ORDER BY c1;
ALTER TABLE aso DROP COLUMN c1595;
ALTER TABLE aso ADD COLUMN extra int DEFAULT 7;
VACUUM FULL aso;
SELECT c1, extra FROM aso ORDER BY c1;
-- A fast default past the 16 MiB a part keeps of one default never reaches sift: PostgreSQL refuses the pg_attribute row that would hold it, and the table stays as it was.
\set VERBOSITY sqlstate
ALTER TABLE aso ADD COLUMN huge text DEFAULT repeat('x', 17 * 1024 * 1024);
\set VERBOSITY default
SELECT count(*) AS huge_columns FROM pg_attribute WHERE attrelid = 'aso'::regclass AND attname = 'huge';
SELECT c1, extra FROM aso ORDER BY c1;
-- sift.table_set_paths refuses a declaration that takes the table past those 1,600 leaves as well, and the table keeps the one it had.
SELECT sift.table_set_paths('aso', 'doc', 'doc->a int, doc->b int, doc->c int, doc->d int, doc->e int');
SELECT c1, doc->>'a' AS a, extra FROM aso ORDER BY c1;
SELECT spec FROM sift.table_paths WHERE relid = 'aso'::regclass;
DROP TABLE aso;
-- A declaration counts the leaves of every declaration committed before it, not those of the snapshot of its REPEATABLE READ transaction: a second session declares paths of d1
-- after the transaction took its snapshot, and the paths of d2 that would take the pair past the 1,600 leaves are refused.
DO $$ BEGIN EXECUTE (SELECT format('CREATE TABLE aso2 (d1 jsonb, d2 jsonb, %s) USING sift_table', string_agg(format('c%s int', g), ', ')) FROM generate_series(1, 1594) g); END $$;
CREATE EXTENSION IF NOT EXISTS dblink;
SELECT dblink_connect('s2', format('dbname=%s user=%s', current_database(), current_user));
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT 1 AS snapshot_taken;
SELECT * FROM dblink('s2', $$SELECT sift.table_set_paths('aso2', 'd1', 'd1->a int, d1->b int')::text$$) AS x(declared text);
SELECT sift.table_set_paths('aso2', 'd2', 'd2->a int, d2->b int, d2->c int');
ROLLBACK;
SELECT dblink_disconnect('s2');
SELECT count(*) AS declarations FROM sift.table_paths WHERE relid = 'aso2'::regclass;
SELECT sift.table_set_paths('aso2', 'd1', NULL);
-- Paths whose identities collide in the 24 bits a part keeps of them are refused when declared, before the table keeps a declaration no store of it could open.
SELECT sift.table_set_paths('aso2', 'd1', 'd1->k3373 int, d1->k4084 int');
SELECT count(*) AS declarations FROM sift.table_paths WHERE relid = 'aso2'::regclass;
SELECT count(*) FROM aso2;
DROP TABLE aso2;
DROP EXTENSION dblink;
