-- The widths of the shapes the aggregate scan holds (UNION ALL arms, virtual leaves, lookup-joined tables, key and read columns of a join, value
-- combinations, float8 operations, leaves of a generic aggregate argument, aggregates sharing a distinct set), at the width of the legacy engine and one past it:
-- a shape the scan runs gives the rows of the normal plan, and one it keeps the normal plan for names the slug of sift.explain_why.
SET client_min_messages = warning;
-- Format 2 (with the test library the index is Format 2 on every run); agg/shape_widths_f1 runs the same statements on Format 1.
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
\ir test/common/sql/agg/shape_widths.sql
