-- A typed leaf cannot store every value a document holds (a string in a number path, a list too long for a unit). The aggregate scan must not
-- raise where the normal plan answers: the rows with such a value are read again from the heap, or the plan stays normal.
-- Every query runs with and without the pushdown; the rows, or the error, must be the same (a result the normal plan raises for may be answered).
-- Format 2; agg/unstorable_values_f1 runs the same statements on Format 1.
SET sift.test_create_format1 = off;
\ir test/common/sql/agg/unstorable_values.sql
