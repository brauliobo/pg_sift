-- The jsonb shapes of the aggregate pushdown (arrays of strings and their lengths, existence tests, the text of any scalar) under forced
-- parallel plans: each query must plan as a Gather over a partial Custom Scan (SiftAgg) with two workers, and its rows must be the rows of the
-- normal plan. mode: parallel (Gather over SiftAgg), serial (SiftAgg alone), none (the normal plan). The pre-aggregates are off: with them a
-- query whose units all answer from them is serial on purpose (starting workers costs more than the answer), and the scan path is what runs
-- in the workers here (agg_preagg_elem_parallel covers the units that answer from the element cubes).
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
-- Format 2 (with the test library the index is Format 2 on every run); agg/jsonb/parallel_f1 runs the same statements on Format 1.
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
\ir test/common/sql/agg/jsonb/parallel.sql
