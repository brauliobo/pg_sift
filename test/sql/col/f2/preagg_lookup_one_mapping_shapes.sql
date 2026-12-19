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
\set width 64
\set slice '1 year'
\set part false
\set shape 'wide granules'
\ir test/common/sql/col/f2/lookup_one_mapping.sql
\set n 256
\set width 16
\set slice '1 day'
\set shape '256 parts'
\ir test/common/sql/col/f2/lookup_one_mapping.sql
\set n 8
\set slice '1 year'
\set part true
\set shape 'part of 8 granules'
\ir test/common/sql/col/f2/lookup_one_mapping.sql
\set n 32
\set shape 'part of 32 granules'
\ir test/common/sql/col/f2/lookup_one_mapping.sql
\set width 64
\set shape 'wide part'
\ir test/common/sql/col/f2/lookup_one_mapping.sql
\set n 1
\set width 16
\set part false
\set shape 'one granule'
\ir test/common/sql/col/f2/lookup_one_mapping.sql
\set n 64
\set shape '64 granules'
\ir test/common/sql/col/f2/lookup_one_mapping.sql
\set part true
\set shape 'part of 64 granules'
\ir test/common/sql/col/f2/lookup_one_mapping.sql
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
