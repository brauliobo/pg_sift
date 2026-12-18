-- A denormalised copy (the facts once for each tenant of their id) is read with the tenant bound by a parameter: a prepared statement (custom plans, then the generic plan from the sixth execution) or a driver's Bind. The generic plan
-- prices the equality like any bound key (the rows of an average key; PostgreSQL's estimate), and on a copy partitioned by the key the scan reads the one partition the parameter
-- selects when it starts, priced as one partition of the average size, not as all of them. Plans and rows only: answers equal the normal plan's,
-- and a prepared statement on the partitioned copy takes its generic plan like one on the single copy.
CREATE EXTENSION pg_sift_helpers;
-- Format 1: the statements of agg/scope/param_plan on Format 1 indexes. The single copy is one unit of all its rows: the cubes of the unit answer the sums and counts by kind (the price
-- credits the rows they answer), and the other classes decode the whole unit for any tenant, which the normal plan matches at the rows of an average tenant and keeps.
SET sift.test_create_format1 = on;
\ir test/common/sql/agg/scope/param_plan.sql
