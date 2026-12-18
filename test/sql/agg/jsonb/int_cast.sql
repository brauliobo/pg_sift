-- The integer cast of a jsonb member the index holds as float8 (`(metrics -> 'k')::int`, `CAST(jsonb_extract_path(metrics, 'k') AS bigint)`) runs in
-- the scan, in a filter, a group key and an aggregate: the cast is PostgreSQL's own over the jsonb the stored float stands for, so it rounds half away from
-- zero, a missing key and a JSON null are NULL and an out of range member raises PostgreSQL's error for the rows that reach it.
SET client_min_messages = warning;
-- Format 2 (with the test library the index is Format 2 on every run); agg/jsonb/int_cast_f1 runs the same statements on Format 1.
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
\ir test/common/sql/agg/jsonb/int_cast.sql
