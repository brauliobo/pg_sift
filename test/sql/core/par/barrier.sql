-- The barrier of the phases of a parallel build (core/parbuild.h), a leader and two workers over two phases, in each scenario one participant stopping
-- (src/core/parbuild_test.c): the leader raises the error of a worker that stopped once joined, an error or the exit of its process, and passes no phase without it;
-- a worker cancelled in its wait at a phase, its arrival counted, lets no other pass that phase without the leader; a leader cancelled in its wait leaves the barrier
-- with no sleep prepared on the memory it ends. The function gives the phases the workers passed.
CREATE EXTENSION pg_sift_test;
SET client_min_messages = notice;
SET max_parallel_workers = 8;
\set VERBOSITY terse
SELECT sift._test_par_barrier('ok') AS passed;
SELECT sift._test_par_barrier('error');
SELECT sift._test_par_barrier('ghost');
SELECT sift._test_par_barrier('fatal');
SELECT sift._test_par_barrier('cancel');
-- the barrier works after each stop
SELECT sift._test_par_barrier('ok') AS passed;
\set VERBOSITY default
DROP EXTENSION pg_sift_test;
