-- The runs of a scope summary build held to a budget smaller than its keys take (col/f2/cube/build_run.c): it writes the keys it holds as a run, cut
-- between two granules or between two keys of one granule, merges the runs in levels, and the object answers as the serial build of the default budget.
CREATE EXTENSION pg_sift_test;
\pset format unaligned
SELECT sift._test_scope_summary('spans', 1);
\pset format aligned
DROP EXTENSION pg_sift_test;
