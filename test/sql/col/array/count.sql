-- count(*) of one element test, with the pushdown and without: the count is the heap's after every kind of write, and the output names how it was answered, not the number of
-- granules, which follows the size of the compressed units of the runner ("counted": no granule was scanned; "listed": the point directory named the rows read). First on a Format 2.0
-- index, whose granules a value no element holds rules out by the dictionaries of the part, then on a Format 1 one: a segment whose units are all clean and all-visible counts the rows of
-- one value from the list of its point directory (an element too common to be listed, a dead row, a page not all-visible and the rows of the write buffer are read). After an INSERT it
-- shows the count only: whether the last page of the segment took rows, and so is still all-visible, depends on the layout of the heap.
CREATE EXTENSION pg_sift;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;

SELECT NOT current_setting('sift.test_create_format1')::bool AS also_f2 \gset
\if :also_f2
SET sift.test_create_format1 = off;
\ir test/common/sql/col/array_count.sql
\endif
SET sift.test_create_format1 = on;
\ir test/common/sql/col/array_count.sql
DROP EXTENSION pg_sift;
