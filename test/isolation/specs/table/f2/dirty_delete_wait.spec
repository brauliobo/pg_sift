# A unique check of another session finds a row that a running transaction deleted or moved, whether the delete is still in the deleter's stage or already in a pending delete of
# the partition: it waits for the deleter (the xmax of the dirty snapshot), then inserts once the delete commits, as on a heap; DO NOTHING inserts the row instead of dropping it.
# requires: build col

setup
{
	DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;
	CREATE TABLE iso_dd (id int PRIMARY KEY, v text) USING sift_table WITH (autovacuum_enabled = off);
	INSERT INTO iso_dd SELECT g, 'old' FROM generate_series(1, 3) g;
}

teardown
{
	DROP TABLE iso_dd;
}

session s1
setup { SET max_parallel_workers_per_gather = 0; }
step s1_begin { BEGIN; }
step s1_delete { DELETE FROM iso_dd WHERE id = 1; }
step s1_move { UPDATE iso_dd SET id = 10 WHERE id = 1; }
step s1_flush { SELECT count(*) FROM iso_dd; }
step s1_commit { COMMIT; }
step s1_abort { ROLLBACK; }

session s2
setup { SET max_parallel_workers_per_gather = 0; }
step s2_insert { INSERT INTO iso_dd VALUES (1, 'new'); }
step s2_nothing { INSERT INTO iso_dd VALUES (1, 'new') ON CONFLICT (id) DO NOTHING; }

session s3
step s3_read { SELECT id, v FROM iso_dd ORDER BY id; }

# the delete is in the stage of s1: s2 waits, then inserts
permutation s1_begin s1_delete s2_insert s1_commit s3_read

# the delete is in a pending delete of the partition: s2 waits, then inserts
permutation s1_begin s1_delete s1_flush s2_insert s1_commit s3_read

# DO NOTHING waits and inserts the row the delete freed
permutation s1_begin s1_delete s2_nothing s1_commit s3_read
permutation s1_begin s1_delete s1_flush s2_nothing s1_commit s3_read

# an update of the key frees the old one
permutation s1_begin s1_move s2_insert s1_commit s3_read

# the delete aborts: the insert fails, DO NOTHING keeps the old row
permutation s1_begin s1_delete s2_insert s1_abort s3_read
permutation s1_begin s1_delete s1_flush s2_nothing s1_abort s3_read
