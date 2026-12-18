-- A correlated child that reads the value of a jsonb_each member (a cast that can raise) runs only for the members a row reaches, with the
-- error of the value it was given; `x IS TRUE` over an existence test selects the rows the test does.
SET client_min_messages = warning;
-- Format 2 (with the test library the index is Format 2 on every run); agg/raw_value_children_f1 runs the same statements on Format 1.
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
\ir test/common/sql/agg/raw_value_children.sql
