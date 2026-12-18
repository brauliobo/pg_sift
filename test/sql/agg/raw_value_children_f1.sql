-- A correlated child that reads the value of a jsonb_each member (a cast that can raise) runs only for the members a row reaches, with the
-- error of the value it was given; `x IS TRUE` over an existence test selects the rows the test does.
SET client_min_messages = warning;
-- Format 1: compare the Format 1 pushdown with the normal plan on the statements of agg/raw_value_children.
SET sift.test_create_format1 = on;
\ir test/common/sql/agg/raw_value_children.sql
