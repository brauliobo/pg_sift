-- Declared paths of a jsonb column of a sift_table (sift.table_set_paths): the path leaves are written next to the exact bytes, and a query that
-- reads a path runs as SiftAgg once every segment has them, with the rows of the plan without it.
CREATE EXTENSION pg_sift_helpers;
-- Format 2 (with the test library the table is Format 2 on every run); table/paths_f1 runs the same statements on Format 1.
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
\ir test/common/sql/table/json_paths.sql
