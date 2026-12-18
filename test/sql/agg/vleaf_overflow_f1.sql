-- A value read through a key of an object leaf with free keys (`m.* float8`: `(m ->> 'k')::float8`, `(m -> 'k')::float8`) or through the length of an array
-- leaf (`jsonb_array_length(doc -> 'l')`) comes from a column of the index that cannot store every JSON value (a string, an object or an array in a number
-- path, a scalar where an array is declared). The scan must read those values as SQL does (the cast of a numeric string converts, the cast of anything else
-- raises PostgreSQL's own error) or keep the normal plan: it never reads such a value as NULL. Every query runs with and without the pushdown; the rows, or
-- the error with its SQLSTATE and message, must be the same.
SET client_min_messages = warning;
-- Format 1: the statements of agg/vleaf_overflow on a Format 1 index.
SET sift.test_create_format1 = on;
\ir test/common/sql/agg/vleaf_overflow.sql
