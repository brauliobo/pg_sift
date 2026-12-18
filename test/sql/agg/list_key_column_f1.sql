-- The keys a CTE of a literal list hands the scan are no more than the constants of its list, for the column the list is of. A CTE that
-- returns a second column (the partner of the listed row) joined to the parents of the facts on that column has keys of its own: the list says
-- nothing of them, so the scan of an index whose parts are sorted by the key is priced for the keys PostgreSQL expects there, not for the one of the list.
-- The cost of the scan is the price sift.explain_why gives it. Every statement is also run with sift.enable_agg = off: the rows must be the same.
-- Format 1: the statements of agg/list_key_column on a Format 1 index, whose units key_cut cuts by the parent. Only the listed column supplies a known key to the estimator.
-- The partner column is priced using the estimated keys, so its scan costs more even when both joins choose SiftAgg.
SET sift.test_create_format1 = on;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET default_statistics_target = 10000;

\set index_opt 'key_cut = parent_id'
\ir test/common/sql/agg/list_key_column.sql
