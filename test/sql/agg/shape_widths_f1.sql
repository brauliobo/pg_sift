-- The widths of the shapes the aggregate scan holds (UNION ALL arms, virtual leaves, lookup-joined tables, key and read columns of a join, value
-- combinations, float8 operations, leaves of a generic aggregate argument, aggregates sharing a distinct set), at the width of the legacy engine and one past it:
-- a shape the scan runs gives the rows of the normal plan, and one it keeps the normal plan for names the slug of sift.explain_why.
SET client_min_messages = warning;
-- Format 1: the statements of agg/shape_widths on a Format 1 index, whose answers are the same and whose pushdown differs.
SET sift.test_create_format1 = on;
\ir test/common/sql/agg/shape_widths.sql
