-- The entity months of a scope summary after a compaction refresh (sift._test_scope_summary('compact_em'), col/f2/cube/test/refresh.c): a member with no
-- pair whose rows all die in the part that goes loses its months, and a member paired while its part compacts keeps the months of its rows in the parts
-- that stay. Each member's months equal its live rows.
CREATE EXTENSION pg_sift_test CASCADE;
SELECT s AS seed, sift._test_scope_summary('compact_em', s) AS lines FROM (VALUES (1), (2), (3), (5)) v(s) ORDER BY 1;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
