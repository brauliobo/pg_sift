# A PREPARE TRANSACTION that fails (a transaction identifier in use) leaves no mark of a prepared transaction on a row it shared with another transaction that still holds it (FOR SHARE):
# once that one commits, the entry is no prepared transaction's and goes, and only the row of the transaction that did prepare stays marked (counted from the marks the cluster had before).

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;
	CREATE TABLE pfs (id int) USING sift_table WITH (autovacuum_enabled = off);
	INSERT INTO pfs SELECT g FROM generate_series(1, 4) g;
	CREATE TABLE pfs_base AS SELECT sift._test_rowlock_prepared() AS marked;
}

teardown
{
	DROP TABLE pfs;
	DROP TABLE pfs_base;
}

session s1
step s1_share { BEGIN; SELECT id FROM pfs WHERE id = 1 FOR SHARE; }
step s1_commit { COMMIT; }

session s2
step s2_prepare { BEGIN; SELECT id FROM pfs WHERE id = 1 FOR SHARE; PREPARE TRANSACTION 'pfs_gid'; }

session s3
step s3_prepare { BEGIN; SELECT id FROM pfs WHERE id = 4 FOR UPDATE; PREPARE TRANSACTION 'pfs_gid'; }
step s3_marked { SELECT sift._test_rowlock_prepared() - marked AS marked FROM pfs_base; }
step s3_rollback_prepared { ROLLBACK PREPARED 'pfs_gid'; }

permutation s3_prepare s1_share s2_prepare s3_marked s1_commit s3_marked s3_rollback_prepared
