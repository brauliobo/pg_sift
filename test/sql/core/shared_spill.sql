-- A file that one process writes and another one reads.
CREATE EXTENSION pg_sift_test;
\set VERBOSITY sqlstate
SELECT sift._test_shared_spill(0) AS files \gset

-- Finish reports bytes that could not be written.
SET temp_file_limit = 0;
SELECT sift._test_shared_spill(5, :files);
RESET temp_file_limit;

SELECT sift._test_shared_spill(1, :files) = :files AS written;
SET debug_parallel_query = on;
SELECT sift._test_shared_spill(2, :files) AS sum_in_worker;
-- A finished file is read only, and closing it does not remove it.
SELECT sift._test_shared_spill(3, :files);
SELECT sift._test_shared_spill(2, :files) AS sum_in_worker;
RESET debug_parallel_query;

-- One file can be deleted by its name, also when it is gone already.
SELECT sift._test_shared_spill(6, :files) = :files AS deleted, sift._test_shared_spill(6, :files) = :files AS again;
SET debug_parallel_query = on;
SELECT sift._test_shared_spill(2, :files);
RESET debug_parallel_query;

-- The set removes its files.
SELECT sift._test_shared_spill(1, :files) = :files AS written;
SELECT sift._test_shared_spill(4, :files) = :files AS removed;
SET debug_parallel_query = on;
SELECT sift._test_shared_spill(2, :files);
RESET debug_parallel_query;
DROP EXTENSION pg_sift_test;
