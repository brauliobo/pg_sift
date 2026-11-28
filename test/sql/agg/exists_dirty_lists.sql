-- The element filters of a list that some documents hold dirty: an EXISTS over the elements with a lookup per element, and a conjunct that may
-- raise next to an unnest of the list. A unit with a document its leaf cannot store keeps the scan, and the rows, or the error (message and
-- SQLSTATE), are those of the normal plan: a dirty document that the query never reaches raises nothing, one it reaches raises what SQL does.
-- A range never holds two rows that raise different errors: which one comes first is the plan's order, not the query's.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
-- Format 2 (with the test library the index is Format 2 on every run); agg/exists_dirty_lists_f1 runs the same statements on Format 1.
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif

\ir test/common/sql/agg/base.sql
\ir test/common/sql/agg/exists_dirty_lists.sql
