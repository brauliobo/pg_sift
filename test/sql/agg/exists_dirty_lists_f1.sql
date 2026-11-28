-- The element filters of a list that some documents hold dirty: an EXISTS over the elements with a lookup per element, and a conjunct that may
-- raise next to an unnest of the list. A unit with a document its leaf cannot store keeps the scan, and the rows, or the error (message and
-- SQLSTATE), are those of the normal plan: a dirty document that the query never reaches raises nothing, one it reaches raises what SQL does.
-- A range never holds two rows that raise different errors: which one comes first is the plan's order, not the query's.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
-- Format 1: the statements of agg/exists_dirty_lists on a Format 1 index, whose answers are the same. Its scan reads no member of a map beside an unnest and casts no member as a jsonb to
-- an integer (SiftJsonbOps.exact_values): the conjuncts that cast a member next to the unnest keep the normal plan.
SET sift.test_create_format1 = on;

\ir test/common/sql/agg/base.sql
\ir test/common/sql/agg/exists_dirty_lists.sql
