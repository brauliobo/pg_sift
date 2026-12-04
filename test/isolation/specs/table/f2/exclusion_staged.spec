# An exclusion constraint of a lossy operator (circles in GiST) reads the values of a conflicting row: a row an INSERT, a COPY or an UPDATE of another transaction staged must be in a part
# already, else the check rechecks a row of nulls, does not wait for the writer and lets two overlapping rows commit. The COPY hands its 100 rows to the stage in one
# batch, at least SIFT_BATCH_MIN_SLOTS: the direct route of a multi-insert.
# requires: build col

setup
{
	DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;
	CREATE TABLE iso_ex (id int, c circle, EXCLUDE USING gist (c WITH &&)) USING sift_table WITH (autovacuum_enabled = off);
	INSERT INTO iso_ex VALUES (0, '<(100,100),1>');
}

teardown
{
	DROP TABLE iso_ex;
}

session s1
setup { SET max_parallel_workers_per_gather = 0; }
step s1_begin { BEGIN; }
step s1_insert { INSERT INTO iso_ex VALUES (1, '<(0,0),2>'); }
step s1_copy { COPY iso_ex FROM PROGRAM 'seq 0 10 990 | sed ''s/.*/&\t<(&,0),2>/'''; }
step s1_update { UPDATE iso_ex SET c = '<(0,0),2>' WHERE id = 0; }
step s1_commit { COMMIT; }

session s2
setup { SET max_parallel_workers_per_gather = 0; }
step s2_insert { INSERT INTO iso_ex VALUES (2, '<(1,0),2>'); }

session s3
step s3_read { SELECT id, c FROM iso_ex ORDER BY id; }
step s3_count { SELECT count(*), min(id), max(id), count(*) FILTER (WHERE id = 2) AS twos FROM iso_ex; }

# s2 waits for the staged insert and fails once it commits
permutation s1_begin s1_insert s2_insert s1_commit s3_read
permutation s1_begin s1_copy s2_insert s1_commit s3_count
permutation s1_begin s1_update s2_insert s1_commit s3_read
