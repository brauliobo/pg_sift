# CREATE INDEX reports its phases and the documents it has done in pg_stat_progress_create_index. The build
# waits to enter each phase for an advisory lock (sift.test_phase_gate + the gate of the phase: SIFT_TEST_PHASE_BM25_SCAN,
# _SPILL, _MERGE, _WRITE) that the other session holds and releases one by one.
# requires: build gates

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	CREATE TABLE iso_prog (id int, body text) WITH (autovacuum_enabled = off);
	INSERT INTO iso_prog SELECT g, 'common w' || (g % 100) || ' u' || g FROM generate_series(1, 20000) g;
	ANALYZE iso_prog;
}

teardown
{
	DROP TABLE iso_prog;
}

session s1
step s1b	{ SET maintenance_work_mem = '1MB'; SET max_parallel_maintenance_workers = 0; SET sift.test_run_docs = 3000;
			  SET sift.test_phase_gate = 1000; CREATE INDEX iso_prog_idx ON iso_prog USING sift (body); }

session s2
step s2h	{ SELECT pg_advisory_lock(1000 + sift._test_phase('SIFT_TEST_PHASE_BM25_SCAN')), pg_advisory_lock(1000 + sift._test_phase('SIFT_TEST_PHASE_BM25_SPILL')), pg_advisory_lock(1000 + sift._test_phase('SIFT_TEST_PHASE_BM25_MERGE')), pg_advisory_lock(1000 + sift._test_phase('SIFT_TEST_PHASE_BM25_WRITE')); }
step s2p	{ SELECT phase, tuples_done > 0 AS some_done, tuples_done <= tuples_total AS within_total, tuples_total FROM pg_stat_progress_create_index
			  WHERE relid = 'iso_prog'::regclass; }
step s2r2	{ SELECT pg_advisory_unlock(1000 + sift._test_phase('SIFT_TEST_PHASE_BM25_SCAN')); }
step s2r3	{ SELECT pg_advisory_unlock(1000 + sift._test_phase('SIFT_TEST_PHASE_BM25_SPILL')); }
step s2r4	{ SELECT pg_advisory_unlock(1000 + sift._test_phase('SIFT_TEST_PHASE_BM25_MERGE')); }
step s2r5	{ SELECT pg_advisory_unlock(1000 + sift._test_phase('SIFT_TEST_PHASE_BM25_WRITE')); }

permutation s2h s1b s2p s2r2 s2p s2r3 s2p s2r4 s2p s2r5
