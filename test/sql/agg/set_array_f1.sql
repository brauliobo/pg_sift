-- A set filter bound as one array parameter (col = ANY($1)) on a generic plan (docs/SET-FILTERS.md): the length of the array is not known to the
-- planner, which assumes 10 elements and prices an index or bitmap scan for them. The scan of Custom Scan (SiftAgg) reads the whole array into a
-- table when it starts, so the generic plan takes it by default (the param_set_elems limit), and the answers are those of the normal plan for every array.
SET default_statistics_target = 10000;
SET client_min_messages = warning;
-- Format 1: the statements of agg/set_array on a Format 1 index, whose answers are the same and whose pushdown differs.
SET sift.test_create_format1 = on;
\set evk_disable_scans true
\ir test/common/sql/agg/set_array.sql
