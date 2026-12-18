-- The integer cast of a jsonb member the index holds as float8 (`(metrics -> 'k')::int`, `CAST(jsonb_extract_path(metrics, 'k') AS bigint)`) runs in
-- the scan, in a filter, a group key and an aggregate: the cast is PostgreSQL's own over the jsonb the stored float stands for, so it rounds half away from
-- zero, a missing key and a JSON null are NULL and an out of range member raises PostgreSQL's error for the rows that reach it.
SET client_min_messages = warning;
-- Format 1: the statements of agg/jsonb/int_cast on a Format 1 index, whose answers are the same and whose pushdown differs.
SET sift.test_create_format1 = on;
\ir test/common/sql/agg/jsonb/int_cast.sql
