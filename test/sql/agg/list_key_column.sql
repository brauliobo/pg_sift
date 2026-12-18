-- The keys a CTE of a literal list hands the scan are no more than the constants of its list, for the column the list is of. A CTE that
-- returns a second column (the partner of the listed row) joined to the parents of the facts on that column has keys of its own: the list says
-- nothing of them, so the scan of an index whose parts are sorted by the key is priced for the keys PostgreSQL expects there, not for the one of the list.
-- The cost of the scan is the price sift.explain_why gives it. Every statement is also run with sift.enable_agg = off: the rows must be the same.
-- Format 2 (with the test library the index is Format 2 on every run), whose parts key_order sorts; agg/list_key_column_f1 runs the same statements on Format 1, whose units key_cut cuts.
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
SET max_parallel_workers_per_gather = 0;

\set index_opt 'key_order = parent_id'
\ir test/common/sql/agg/list_key_column.sql
