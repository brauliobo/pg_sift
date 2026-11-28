-- Format 1: the statements of agg/generic_plan_shapes on a Format 1 index, whose index-only scan returns a row in tens of nanoseconds: it keeps the lists, the
-- date window and the generic aggregates of an entity (a tie of the two plans, 3.5 against 4.0 ms), and the scan keeps the custom aggregates and the top rows.
CREATE EXTENSION pg_sift;
SET sift.test_create_format1 = on;
\ir test/common/sql/agg/generic_plan_shapes.sql
