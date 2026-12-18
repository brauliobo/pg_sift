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
\set n 63
\ir test/common/sql/col/f2/packed_distinct_delete.sql
\set n 64
\ir test/common/sql/col/f2/packed_distinct_delete.sql
\set n 65
\ir test/common/sql/col/f2/packed_distinct_delete.sql
\set n 128
\ir test/common/sql/col/f2/packed_distinct_delete.sql
\set n 1000
\ir test/common/sql/col/f2/packed_distinct_delete.sql
\set n 8192
\ir test/common/sql/col/f2/packed_distinct_delete.sql
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
