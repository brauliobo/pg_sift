\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET maintenance_work_mem = '64MB';
CREATE FUNCTION pg_temp.settle(idx regclass, OUT steps int) LANGUAGE plpgsql AS $$
BEGIN
    steps := 1;
    WHILE (SELECT more FROM pg_temp.refresh(idx, 10, 0)) AND steps < 10 LOOP
        steps := steps + 1;
    END LOOP;
END $$;
\set n 32
\set width 16
\set slice '1 year'
\set part false
\set shape 'granules'
\ir test/common/sql/col/f2/lookup_mapping_edits.sql
\set part true
\set shape 'part'
\ir test/common/sql/col/f2/lookup_mapping_edits.sql
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
