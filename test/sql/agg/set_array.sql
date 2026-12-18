-- A set filter bound as one array parameter (col = ANY($1)) on a generic plan (docs/SET-FILTERS.md): the length of the array is not known to the
-- planner, which assumes 10 elements and prices an index or bitmap scan for them. The scan of Custom Scan (SiftAgg) reads the whole array into a
-- table when it starts, so the generic plan takes it by default (the param_set_elems limit), and the answers are those of the normal plan for every array.
SET default_statistics_target = 10000;
SET client_min_messages = warning;
-- Format 2 (with the test library the index is Format 2 on every run); agg/set_array_f1 runs the same statements on Format 1.
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
\set evk_disable_scans false
\ir test/common/sql/agg/set_array.sql
