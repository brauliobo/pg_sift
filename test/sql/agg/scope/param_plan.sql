-- A denormalised copy (the facts once for each tenant of their id) is read with the tenant bound by a parameter: a prepared statement (custom plans, then the generic plan from the sixth execution) or a driver's Bind. The generic plan
-- prices the equality like any bound key (the rows of an average key; PostgreSQL's estimate), and on a copy partitioned by the key the scan reads the one partition the parameter
-- selects when it starts, priced as one partition of the average size, not as all of them. Plans and rows only: every statement keeps the scan, answers equal the normal plan's,
-- and a prepared statement on the partitioned copy takes its generic plan like one on the single copy.
CREATE EXTENSION pg_sift_helpers;
-- Format 2 (with the test library the index is Format 2 on every run); agg/scope/param_plan_f1 runs the same statements on Format 1.
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
\ir test/common/sql/agg/scope/param_plan.sql
