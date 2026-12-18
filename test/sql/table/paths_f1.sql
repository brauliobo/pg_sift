-- Declared paths of a jsonb column of a sift_table (sift.table_set_paths): the path leaves are written next to the exact bytes, and a query that
-- reads a path runs as SiftAgg once every segment has them, with the rows of the plan without it.
CREATE EXTENSION pg_sift_helpers;
-- Format 1: the statements of table/paths on a Format 1 table, whose answers are the same and whose pushdown differs: Format 1 reads no integer cast of a path,
-- and a value of another type than its leaf's keeps the normal plan for the queries that read the leaf.
SET sift.test_create_format1 = on;
\ir test/common/sql/table/json_paths.sql
