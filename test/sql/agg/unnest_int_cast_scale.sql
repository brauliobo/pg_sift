-- A JSON number with digits after its point (3.0) is no integer to the input function of an integer type: `(e ->> 'qty')::int4` of a member, `value::int4` of jsonb_each_text and an int4
-- column of jsonb_to_recordset raise 22P02 for it, and the integer leaves of the index do not hold it, on both formats. The cast of the jsonb (jsonb_each) rounds it, as PostgreSQL does, and
-- a number with no digits after its point (1e2) is an integer. The integer cast of the `->>` text of an integer key reads the leaf and casts the others from their text.
SET client_min_messages = warning;
-- Format 2 (with the test library the index is Format 2 on every run); agg/unnest_int_cast_scale_f1 runs the same statements on Format 1.
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
\ir test/common/sql/agg/unnest_int_cast_scale.sql
