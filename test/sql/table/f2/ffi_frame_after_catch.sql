-- PL/pgSQL catches an error that jumped over frames of sift: the statement that runs the block finds its own frame on top again.
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
CREATE TABLE ffc (id int PRIMARY KEY, v int) USING sift_table;
INSERT INTO ffc VALUES (1, 0);
DO $$
BEGIN
    PERFORM set_config('sift.test_dsm_fail', 'cd_stage_add', true);
    UPDATE ffc SET v = 1;
EXCEPTION WHEN out_of_memory THEN
    RAISE NOTICE 'caught';
END $$;
SELECT v FROM ffc;
DROP TABLE ffc;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
