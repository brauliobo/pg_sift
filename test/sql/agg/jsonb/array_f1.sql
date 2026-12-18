-- Scalar arrays and array lengths of a jsonb column in the aggregate pushdown: jsonb_array_elements_text of an array of strings, the
-- existence and containment tests (?, ?|, ?&, @>, <@) on it, and jsonb_array_length as a key, a filter and an argument. Every query runs
-- with and without the pushdown, the rows must be the same, and `pushed` says whether the plan is a Custom Scan (SiftAgg).
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
-- Format 1: the statements of agg/jsonb/array on a Format 1 index, whose answers are the same and whose pushdown differs.
SET sift.test_create_format1 = on;
\ir test/common/sql/agg/jsonb/array.sql
