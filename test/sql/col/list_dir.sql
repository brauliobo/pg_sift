-- the lists of a jsonb document (paths 'tags[] text, ids[] int4'): a point directory lists the rows that own each value, once however many times the row holds it, and a test on a value reads those rows
-- and not the units. Every query runs with and without the pushdown and the rows must be the same; the shapes with 'scan' ran the pushdown. The same after every kind of write, and col_verify checks the
-- directory against the chunks each time.
-- First on Format 2.0 indexes, then on Format 1 ones.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
SET client_min_messages = warning;

SELECT NOT current_setting('sift.test_create_format1')::bool AS also_f2 \gset
\if :also_f2
SET sift.test_create_format1 = off;
\ir test/common/sql/col/list_dir.sql
\endif
SET sift.test_create_format1 = on;
\ir test/common/sql/col/list_dir.sql
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift;
