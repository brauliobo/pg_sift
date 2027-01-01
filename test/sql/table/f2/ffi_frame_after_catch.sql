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
CREATE FUNCTION nested_catch(int) RETURNS bigint LANGUAGE plpgsql AS $$
BEGIN
    BEGIN
        PERFORM set_config('sift.test_dsm_fail', 'cd_stage_add', true);
        UPDATE ffc SET v = 2;
        RAISE EXCEPTION 'expected an allocation failure';
    EXCEPTION WHEN out_of_memory THEN
        NULL;
    END;
    RETURN sift._test_guard(2) + (SELECT v FROM ffc);
END $$;
BEGIN;
SAVEPOINT outer_call;
SELECT sift._test_guard(7, 'nested_catch(int)', 0) AS resumed;
ROLLBACK TO outer_call;
SELECT sift._test_guard(7, 'nested_catch(int)', 0) AS resumed;
COMMIT;
DROP FUNCTION nested_catch(int);
CREATE FUNCTION nested_copy() RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN
    RETURN sift._test_in_copy();
END $$;
CREATE TABLE copy_depth (id int, direct boolean DEFAULT sift._test_in_copy(), nested boolean DEFAULT nested_copy());
COPY copy_depth (id) FROM STDIN;
1
\.
SELECT * FROM copy_depth;
DROP TABLE copy_depth;
DROP FUNCTION nested_copy();
DROP TABLE ffc;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
