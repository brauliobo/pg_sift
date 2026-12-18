-- A typed leaf cannot store every value a document holds (a string in a number path, a list too long for a unit). The aggregate scan must not
-- raise where the normal plan answers: the rows with such a value are read again from the heap, or the plan stays normal.
-- Every query runs with and without the pushdown; the rows, or the error, must be the same (a result the normal plan raises for may be answered).
-- Format 1: the statements of agg/unstorable_values on a Format 1 index, whose answers are the same and whose pushdown differs (no value of an exception, no member under an unnest).
SET sift.test_create_format1 = on;
\ir test/common/sql/agg/unstorable_values.sql
