# The lock an UPDATE takes compares the unique key of the row as it reads now, through a column delta written before the unique index existed, not the key the part keeps: an update of
# another column takes the no-key lock and does not wait for a FOR KEY SHARE holder (a foreign key check), while a change of the key takes the key lock and waits.

setup
{
	DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;
	CREATE TABLE kcd (id int, k int, v int) USING sift_table WITH (autovacuum_enabled = off);
	INSERT INTO kcd VALUES (1, 1, 0), (2, 10, 0);
}
setup { UPDATE kcd SET k = 2 WHERE id = 1; }
setup { CREATE UNIQUE INDEX kcd_k ON kcd (k); }

teardown
{
	DROP TABLE kcd;
}

session s1
setup { SET max_parallel_workers_per_gather = 0; }
step s1_touch { UPDATE kcd SET v = v + 1 WHERE id = 1; }
step s1_move_key { UPDATE kcd SET k = 3 WHERE id = 1; }

session s2
step s2_keyshare { BEGIN; SELECT id, k FROM kcd WHERE id = 1 FOR KEY SHARE; }
step s2_commit { COMMIT; }

session s3
step s3_read { SELECT id, k, v FROM kcd ORDER BY id; }

permutation s2_keyshare s1_touch s2_commit s3_read
permutation s2_keyshare s1_move_key s2_commit s3_read
