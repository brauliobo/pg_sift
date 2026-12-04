# A unique check meets a row that another transaction deleted after its row locks escalated (rowlock_escalate_at=4): the row has no entry of tier 1 that names the deleter, so the dirty
# snapshot learns it from the coarse lock of the partition, waits for it, and the INSERT of the deleted key goes on once the delete commits instead of raising a spurious 23505.
# A tier-1 entry left on the row by an earlier FOR SHARE that names no deleter does not hide that coarse lock.

setup
{
	DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;
	CREATE TABLE dde (id int PRIMARY KEY, v int) USING sift_table WITH (autovacuum_enabled = off);
	INSERT INTO dde SELECT g, g FROM generate_series(1, 20) g;
}

teardown
{
	DROP TABLE dde;
}

session s0
step s0_share { BEGIN; SELECT id FROM dde WHERE id = 5 FOR SHARE; COMMIT; }

session s1
setup { SET sift.test_limits = 'rowlock_escalate_at=4'; SET max_parallel_workers_per_gather = 0; }
step s1_delete { BEGIN; DELETE FROM dde WHERE id <= 10; }
step s1_commit { COMMIT; }
step s1_rollback { ROLLBACK; }

session s2
step s2_insert { INSERT INTO dde VALUES (5, 500); }

session s3
step s3_read { SELECT id, v FROM dde WHERE id <= 10 ORDER BY id; }

permutation s1_delete s2_insert s1_commit s3_read
permutation s1_delete s2_insert s1_rollback s3_read
permutation s0_share s1_delete s2_insert s1_commit s3_read
permutation s0_share s1_delete s2_insert s1_rollback s3_read
